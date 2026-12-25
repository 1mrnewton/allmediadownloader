//! The last-resort extractor: direct media links, and pages that describe
//! their media in standard markup (Open Graph, Twitter cards, JSON-LD,
//! `<video>`/`<audio>` tags) or link an HLS/DASH manifest.

use allmedia_types::{Format, FormatKind, MediaInfo, Protocol, Thumbnail};
use serde_json::{Map, Value};
use tracing::debug;
use url::Url;

use crate::{
    BoxFuture, ExtractCx, ExtractError, Extraction, Extractor, drm, html,
    manifest::{self, Offer, Seen},
    util::{
        ext_from_mime, ext_from_url, is_media_ext, is_media_mime, kind_from_mime, name_from_url,
        new_format, new_media, parse_iso_duration, protocol_from_ext,
    },
};

const ID: &str = "generic";
/// Deepest JSON-LD nesting we look into.
const MAX_JSON_DEPTH: usize = 8;
/// The most stream manifests read for one page, so that a page cannot send
/// us off to fetch thousands. Real pages link one to three.
const MAX_MANIFESTS: usize = 16;
/// Extensions of links that lead to web pages.
const PAGE_EXTS: &[&str] = &[
    "html", "htm", "xhtml", "shtml", "phtml", "php", "php3", "php5", "asp", "aspx", "ashx", "jsp",
    "jspx", "jsf", "do", "cgi", "cfm",
];

/// Handles any `http(s)` link. Register it as the registry's fallback.
#[derive(Debug, Clone, Copy, Default)]
pub struct Generic;

impl Extractor for Generic {
    fn id(&self) -> &'static str {
        ID
    }

    fn matches(&self, url: &Url) -> bool {
        matches!(url.scheme(), "http" | "https")
    }

    fn extract<'a>(
        &'a self,
        cx: &'a ExtractCx,
        url: &'a Url,
    ) -> BoxFuture<'a, Result<Extraction, ExtractError>> {
        Box::pin(async move {
            if drm::is_listed_service(cx, url) {
                return Err(ExtractError::Drm);
            }
            let response = cx
                .get(
                    url,
                    &[("Accept", "text/html,application/xhtml+xml,*/*;q=0.8")],
                )
                .await?;
            let final_url = response.url().clone();
            let mime = response
                .headers()
                .get(allmedia_net::header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_owned();
            let html_page = mime.contains("html");
            let ext_says_media = ext_from_url(&final_url).is_some_and(|e| is_media_ext(&e));
            if is_media_mime(&mime) || (!html_page && ext_says_media) {
                let size = response.content_length();
                let info = direct(&final_url, &mime, size);
                if drm::is_manifest_type(&info.formats[0].ext, &mime) {
                    let page = cx.read_text(response).await;
                    let info = direct_stream(cx, info, page).await?;
                    return Ok(Extraction::Media(Box::new(info)));
                }
                // Dropping the response stops the transfer; the accelerator
                // fetches the file itself.
                drop(response);
                return Ok(Extraction::Media(Box::new(info)));
            }
            let to_save = response
                .headers()
                .get(allmedia_net::header::CONTENT_DISPOSITION)
                .is_some_and(|v| is_attachment(v.as_bytes()));
            if !html_page || to_save {
                return Err(ExtractError::PlainFile(final_url));
            }
            if !same_host(url, &final_url) {
                // A short link to a page elsewhere: that site may have an
                // extractor of its own. If not, the registry comes back here
                // with the final link, which stays on its host.
                return Ok(Extraction::Redirect(final_url));
            }
            let (page_url, page) = cx.read_text(response).await?;
            let ext = ext_from_url(&page_url).unwrap_or_default();
            if drm::is_manifest_type(&ext, "") && drm::is_manifest(&page) {
                // A manifest the server calls a web page.
                let info = direct(&page_url, "", None);
                let info = direct_stream(cx, info, Ok((page_url, page))).await?;
                return Ok(Extraction::Media(Box::new(info)));
            }
            match from_page(&page_url, &page) {
                Ok(Extraction::Media(info)) => {
                    let info = read_streams(cx, *info).await?;
                    Ok(Extraction::Media(Box::new(info)))
                }
                // Some servers call every file a web page.
                Err(ExtractError::NoMedia(link)) if names_a_file(&link) => {
                    Err(ExtractError::PlainFile(link))
                }
                other => other,
            }
        })
    }
}

/// Puts what the manifests of `info` offer in the place of the streams that
/// stand for them. [`ExtractError::Drm`] if nothing but protected streams
/// was found.
async fn read_streams(cx: &ExtractCx, mut info: MediaInfo) -> Result<MediaInfo, ExtractError> {
    let mut list = Listing::default();
    let mut seen = Seen::default();
    let mut manifests = 0;
    // The headers the streams themselves would be fetched with.
    let headers: Vec<(String, String)> = info
        .http_headers
        .iter()
        .map(|(name, value)| (name.clone(), value.clone()))
        .collect();
    for found in std::mem::take(&mut info.formats) {
        if found.protocol == Protocol::Http {
            list.add_file(found);
            continue;
        }
        if list.has(&found.url) {
            // One quality of a stream that is listed already.
            continue;
        }
        manifests += 1;
        if manifests > MAX_MANIFESTS {
            // Not checked, so not offered.
            continue;
        }
        let offer = manifest::read_once(cx, &found.url, &headers, &mut seen).await;
        list.add_stream(found, offer);
    }
    list.into_media(info)
}

/// [`read_streams`] for a link straight to a manifest, whose reply is here.
async fn direct_stream(
    cx: &ExtractCx,
    mut info: MediaInfo,
    reply: Result<(Url, String), ExtractError>,
) -> Result<MediaInfo, ExtractError> {
    let mut list = Listing::default();
    for found in std::mem::take(&mut info.formats) {
        let offer = match &reply {
            Ok((url, text)) => {
                manifest::read_text(cx, &found.url, url, text, &[], &mut Seen::default()).await
            }
            Err(_) => {
                // Broken off on the way.
                list.add_unread(found);
                continue;
            }
        };
        list.add_stream(found, offer);
    }
    list.into_media(info)
}

/// The formats of a page while its manifests are read.
#[derive(Default)]
struct Listing {
    formats: Vec<Format>,
    duration_ms: Option<u64>,
    /// A format is not from a live stream, or not known to be.
    any_recorded: bool,
    /// Why a stream is not in the list. DRM goes before other reasons.
    refusal: Option<ExtractError>,
}

impl Listing {
    fn has(&self, url: &Url) -> bool {
        self.formats.iter().any(|f| f.url == *url)
    }

    fn add_file(&mut self, file: Format) {
        self.any_recorded = true;
        self.formats.push(file);
    }

    /// A manifest the network kept from us: offered as found, because the
    /// download may have better luck.
    fn add_unread(&mut self, found: Format) {
        self.add_file(found);
    }

    fn add_stream(&mut self, found: Format, offer: Result<Offer, ExtractError>) {
        let offer = match offer {
            Ok(offer) => offer,
            Err(ExtractError::Net(error)) => {
                debug!(url = %found.url, %error, "manifest not read");
                return self.add_unread(found);
            }
            Err(error) => {
                debug!(url = %found.url, %error, "stream not offered");
                if self.refusal.is_none() || matches!(error, ExtractError::Drm) {
                    self.refusal = Some(error);
                }
                return;
            }
        };
        self.any_recorded |= !offer.is_live;
        self.duration_ms = self.duration_ms.or(offer.duration_ms);
        match offer.formats.as_slice() {
            // The link has one quality, and is that quality's own.
            [only] if offer.is_one_quality(&found.url) => self.formats.push(Format {
                ext: only.ext.clone(),
                ..found
            }),
            // The page may have named one of these qualities before.
            several => {
                self.formats
                    .retain(|f| !several.iter().any(|s| s.url == f.url));
                self.formats.extend(offer.formats);
            }
        }
    }

    fn into_media(self, mut info: MediaInfo) -> Result<MediaInfo, ExtractError> {
        if self.formats.is_empty() {
            return Err(match self.refusal {
                None | Some(ExtractError::NoMedia(_)) => ExtractError::NoMedia(info.webpage_url),
                Some(error) => error,
            });
        }
        info.formats = self.formats;
        // Two manifests on a page may use the same ids.
        manifest::unique_ids(&mut info.formats);
        info.duration_ms = info.duration_ms.or(self.duration_ms);
        info.is_live = !self.any_recorded;
        Ok(info)
    }
}

/// Whether the link's last path segment has an extension, and not one of a
/// web page. Digits alone are no extension: `/release-1.2` is a page.
fn names_a_file(url: &Url) -> bool {
    ext_from_url(url).is_some_and(|ext| {
        ext.contains(|c: char| c.is_ascii_alphabetic()) && !PAGE_EXTS.contains(&ext.as_str())
    })
}

/// Whether a `Content-Disposition` says that the reply is a file to save and
/// not something to show: its type is `attachment`, in any case. Some servers
/// leave out the `;` after it.
fn is_attachment(disposition: &[u8]) -> bool {
    disposition
        .trim_ascii()
        .split(|b| *b == b';' || b.is_ascii_whitespace())
        .next()
        .is_some_and(|kind| kind.eq_ignore_ascii_case(b"attachment"))
}

/// Whether both are on one host, not counting a leading `www.`: moving
/// between `site.com` and `www.site.com` is not leaving the site.
fn same_host(a: &Url, b: &Url) -> bool {
    fn host(url: &Url) -> Option<&str> {
        url.host_str().map(|h| h.strip_prefix("www.").unwrap_or(h))
    }
    host(a) == host(b)
}

/// A link straight to a media file or manifest.
fn direct(url: &Url, mime: &str, size: Option<u64>) -> MediaInfo {
    let ext = ext_from_url(url)
        .filter(|e| is_media_ext(e))
        .or_else(|| ext_from_mime(mime).map(str::to_owned))
        .unwrap_or_else(|| fallback_ext(mime).to_owned());
    let protocol = protocol_from_ext(&ext);
    let format = Format {
        filesize: size.filter(|_| protocol == Protocol::Http),
        ..format("direct", url.clone(), &ext, mime)
    };
    media(url, name_from_url(url), vec![format])
}

/// The extension to use when neither the link nor a known MIME type gives one.
fn fallback_ext(mime: &str) -> &'static str {
    match kind_from_mime(mime, "") {
        FormatKind::AudioOnly => "mp3",
        _ => "mp4",
    }
}

/// Finds media described by a page's markup. No I/O; `page_url` resolves
/// relative links. A stream is listed as found, as one format: only
/// [`Generic`] reads its manifest, lists what is in it and leaves out what is
/// under DRM.
pub fn from_page(page_url: &Url, page: &str) -> Result<Extraction, ExtractError> {
    let meta = html::meta(page);
    let get = |key: &str| html::meta_value(&meta, key);
    let ld = json_ld_media(page);

    let mut found = Found::new(page_url);

    // Open Graph and Twitter cards.
    let og_type = get("og:video:type");
    for key in ["og:video:secure_url", "og:video:url", "og:video"] {
        if let Some(link) = get(key) {
            found.add("og", link, og_type);
        }
    }
    if let Some(link) = get("twitter:player:stream") {
        found.add("twitter", link, get("twitter:player:stream:content_type"));
    }
    if let Some(link) = get("twitter:player") {
        found.add("twitter", link, Some("text/html"));
    }
    for key in ["og:audio:secure_url", "og:audio:url", "og:audio"] {
        if let Some(link) = get(key) {
            found.add("og", link, get("og:audio:type"));
        }
    }
    // JSON-LD VideoObject / AudioObject.
    for object in &ld {
        if let Some(link) = object.get("contentUrl").and_then(Value::as_str) {
            found.add(
                "ld",
                link,
                object.get("encodingFormat").and_then(Value::as_str),
            );
        }
        if let Some(link) = object.get("embedUrl").and_then(Value::as_str) {
            found.add("ld", link, Some("text/html"));
        }
    }
    // Plain HTML5 players.
    for name in ["video", "audio", "source"] {
        for tag in html::tags(page, name) {
            if let Some(link) = tag.attr("src") {
                found.add("html", link, tag.attr("type"));
            }
        }
    }
    // Manifests mentioned anywhere (inline player configs).
    for link in manifest_links(page) {
        found.add("manifest", &link, None);
    }

    if found.formats.is_empty() {
        // Only an embedded player: let whichever extractor knows that site
        // take it.
        return match found.embed {
            Some(embed) if embed != *page_url => Ok(Extraction::Redirect(embed)),
            _ => Err(ExtractError::NoMedia(page_url.clone())),
        };
    }

    // Size hints from Open Graph apply to the Open Graph video.
    let og_w = get("og:video:width").and_then(|v| v.parse().ok());
    let og_h = get("og:video:height").and_then(|v| v.parse().ok());
    for f in found.formats.iter_mut().filter(|f| f.id.starts_with("og-")) {
        if f.kind.has_video() {
            f.width = f.width.or(og_w);
            f.height = f.height.or(og_h);
        }
    }

    let ld_str = |key: &str| {
        ld.iter()
            .find_map(|o| o.get(key).and_then(Value::as_str))
            .map(|s| html::unescape(s).into_owned())
    };
    let title = get("og:title")
        .or_else(|| get("twitter:title"))
        .map(str::to_owned)
        .or_else(|| ld_str("name"))
        .or_else(|| html::title(page))
        .unwrap_or_else(|| name_from_url(page_url));

    let mut info = media(page_url, title, found.formats);
    // Many hosts serve a file only to visitors of the page it is on.
    info.http_headers
        .insert("Referer".into(), referer(page_url));
    info.description = get("og:description")
        .or_else(|| get("description"))
        .map(str::to_owned)
        .or_else(|| ld_str("description"));
    info.duration_ms = ld_str("duration")
        .and_then(|d| parse_iso_duration(&d))
        .or_else(|| {
            get("og:video:duration")
                .or_else(|| get("video:duration"))
                .and_then(|s| s.parse::<u64>().ok())
                .and_then(|secs| secs.checked_mul(1000))
        })
        .and_then(manifest::real_duration);
    let thumbs = get("og:image")
        .or_else(|| get("twitter:image"))
        .map(str::to_owned)
        .into_iter()
        .chain(ld.iter().flat_map(|o| strings(o.get("thumbnailUrl"))));
    for thumb in thumbs {
        if let Ok(url) = page_url.join(&thumb)
            && !info.thumbnails.iter().any(|t| t.url == url)
        {
            info.thumbnails.push(Thumbnail {
                url,
                width: None,
                height: None,
            });
        }
    }
    Ok(Extraction::Media(Box::new(info)))
}

/// The page as a `Referer`: without the parts a browser never sends.
fn referer(page: &Url) -> String {
    let mut page = page.clone();
    page.set_fragment(None);
    // These fail only for URLs without a host, which have no login either.
    let _ = page.set_username("");
    let _ = page.set_password(None);
    page.into()
}

/// Candidate links, de-duplicated, in the order found.
struct Found<'a> {
    page: &'a Url,
    formats: Vec<Format>,
    counts: Vec<(&'static str, usize)>,
    embed: Option<Url>,
}

impl<'a> Found<'a> {
    fn new(page: &'a Url) -> Self {
        Self {
            page,
            formats: Vec::new(),
            counts: Vec::new(),
            embed: None,
        }
    }

    fn add(&mut self, source: &'static str, link: &str, mime: Option<&str>) {
        let Ok(url) = self.page.join(link.trim()) else {
            return;
        };
        if !matches!(url.scheme(), "http" | "https") {
            return; // blob:, data:, javascript:
        }
        if self.formats.iter().any(|f| f.url == url) {
            return;
        }
        let ext = ext_from_url(&url)
            .filter(|e| is_media_ext(e))
            .or_else(|| mime.and_then(ext_from_mime).map(str::to_owned));
        let Some(ext) = ext else {
            // Not a media file: an HTML player page, or unknown.
            if mime.is_some_and(|m| m.contains("html")) || source != "html" {
                self.embed.get_or_insert(url);
            }
            return;
        };
        let n = match self.counts.iter_mut().find(|(s, _)| *s == source) {
            Some((_, n)) => {
                *n += 1;
                *n
            }
            None => {
                self.counts.push((source, 0));
                0
            }
        };
        self.formats.push(format(
            &format!("{source}-{n}"),
            url,
            &ext,
            mime.unwrap_or(""),
        ));
    }
}

fn format(id: &str, url: Url, ext: &str, mime: &str) -> Format {
    Format {
        kind: kind_from_mime(mime, ext),
        ..new_format(id, url, ext)
    }
}

fn media(url: &Url, title: String, formats: Vec<Format>) -> MediaInfo {
    new_media(ID, name_from_url(url), title, url.clone(), formats)
}

/// Every `VideoObject`, `AudioObject` or `MediaObject` in the page's JSON-LD,
/// however deeply nested (`@graph`, `video`, `mainEntity`, ...).
fn json_ld_media(page: &str) -> Vec<Map<String, Value>> {
    fn walk(value: &Value, depth: usize, out: &mut Vec<Map<String, Value>>) {
        if depth > MAX_JSON_DEPTH {
            return;
        }
        match value {
            Value::Object(object) => {
                let is_media = strings(object.get("@type"))
                    .iter()
                    .any(|t| matches!(t.as_str(), "VideoObject" | "AudioObject" | "MediaObject"));
                if is_media {
                    out.push(object.clone());
                }
                for v in object.values() {
                    walk(v, depth + 1, out);
                }
            }
            Value::Array(items) => items.iter().for_each(|v| walk(v, depth + 1, out)),
            _ => {}
        }
    }
    let mut out = Vec::new();
    for script in html::scripts(page, "application/ld+json") {
        if let Ok(value) = serde_json::from_str::<Value>(script.trim()) {
            walk(&value, 0, &mut out);
        }
    }
    out
}

/// A JSON string, or the strings in a JSON array.
fn strings(value: Option<&Value>) -> Vec<String> {
    match value {
        Some(Value::String(s)) => vec![s.clone()],
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(|v| v.as_str().map(str::to_owned))
            .collect(),
        _ => Vec::new(),
    }
}

/// Absolute `.m3u8`/`.mpd` links anywhere in the page, including inside
/// scripts where `/` is often escaped as `\/`.
fn manifest_links(page: &str) -> Vec<String> {
    let text = page.replace("\\/", "/");
    let mut out: Vec<String> = Vec::new();
    let mut from = 0;
    while let Some(i) = text[from..].find("http") {
        let start = from + i;
        let end = text[start..]
            .find(|c: char| matches!(c, '"' | '\'' | '<' | '>' | '\\' | '`') || c.is_whitespace())
            .map_or(text.len(), |e| start + e);
        from = end.max(start + 4);
        let candidate = &text[start..end];
        if !(candidate.starts_with("http://") || candidate.starts_with("https://")) {
            continue;
        }
        let path = candidate.split(['?', '#']).next().unwrap_or("");
        let is_manifest = path.ends_with(".m3u8") || path.ends_with(".mpd");
        let candidate = html::unescape(candidate).into_owned();
        if is_manifest && !out.contains(&candidate) {
            out.push(candidate);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page_url() -> Url {
        Url::parse("https://site.example/watch/42").expect("url")
    }

    fn media_of(page: &str) -> MediaInfo {
        match from_page(&page_url(), page) {
            Ok(Extraction::Media(m)) => *m,
            other => panic!("expected media, got {other:?}"),
        }
    }

    #[test]
    fn open_graph_video() {
        let m = media_of(
            r#"<meta property="og:title" content="Sunset">
               <meta property="og:video" content="https://cdn.example/v/42.mp4">
               <meta property="og:video:secure_url" content="https://cdn.example/v/42.mp4">
               <meta property="og:video:width" content="1280">
               <meta property="og:video:height" content="720">
               <meta property="og:image" content="/thumbs/42.jpg">"#,
        );
        assert_eq!(m.title, "Sunset");
        assert_eq!(m.formats.len(), 1, "duplicates are merged");
        let f = &m.formats[0];
        assert_eq!((f.id.as_str(), f.ext.as_str()), ("og-0", "mp4"));
        assert_eq!((f.width, f.height), (Some(1280), Some(720)));
        assert_eq!(f.kind, FormatKind::Muxed);
        assert_eq!(
            m.thumbnails[0].url.as_str(),
            "https://site.example/thumbs/42.jpg"
        );
    }

    #[test]
    fn json_ld_in_a_graph() {
        let m = media_of(
            r#"<title>Fallback</title>
               <script type="application/ld+json">
               {"@context":"https://schema.org","@graph":[
                 {"@type":"WebPage","name":"page"},
                 {"@type":["VideoObject"],"name":"Talk &amp; demo",
                  "contentUrl":"https://cdn.example/talk.webm",
                  "thumbnailUrl":["https://cdn.example/t1.jpg","https://cdn.example/t2.jpg"],
                  "duration":"PT12M5S"}]}
               </script>"#,
        );
        assert_eq!(m.title, "Talk & demo");
        assert_eq!(m.duration_ms, Some(725_000));
        assert_eq!(m.formats[0].ext, "webm");
        assert_eq!(m.thumbnails.len(), 2);
    }

    #[test]
    fn html5_tags_and_manifests() {
        let m = media_of(
            r#"<title>Radio</title>
               <audio src="/stream/show.mp3"></audio>
               <video><source src="clip.mp4" type="video/mp4"><source src="blob:x"></video>
               <script>player.setup({"hls":"https:\/\/cdn.example\/live\/master.m3u8?token=a&amp;b=1"})</script>"#,
        );
        assert_eq!(m.title, "Radio");
        let ids: Vec<_> = m.formats.iter().map(|f| f.id.as_str()).collect();
        assert_eq!(ids, ["html-0", "html-1", "manifest-0"]);
        assert_eq!(m.formats[0].kind, FormatKind::AudioOnly);
        assert_eq!(
            m.formats[1].url.as_str(),
            "https://site.example/watch/clip.mp4"
        );
        assert_eq!(m.formats[2].protocol, Protocol::Hls);
        assert_eq!(
            m.formats[2].url.as_str(),
            "https://cdn.example/live/master.m3u8?token=a&b=1"
        );
    }

    #[test]
    fn embedded_player_redirects() {
        let page = r#"<meta property="og:video" content="https://player.example/embed/9">
                      <meta property="og:video:type" content="text/html">"#;
        match from_page(&page_url(), page) {
            Ok(Extraction::Redirect(u)) => assert_eq!(u.as_str(), "https://player.example/embed/9"),
            other => panic!("expected redirect, got {other:?}"),
        }
    }

    #[test]
    fn page_media_carries_a_referer() {
        let page = Url::parse("https://me:pw@site.example/watch?v=42#t=9").expect("url");
        let Ok(Extraction::Media(m)) = from_page(&page, r#"<video src="/a.mp4">"#) else {
            panic!("expected media");
        };
        assert_eq!(
            m.http_headers.get("Referer").map(String::as_str),
            Some("https://site.example/watch?v=42")
        );
        // A direct link was not found on a page.
        let file = Url::parse("https://cdn.example/a.mp4").expect("url");
        assert!(direct(&file, "video/mp4", None).http_headers.is_empty());
    }

    #[test]
    fn no_media() {
        assert!(matches!(
            from_page(&page_url(), "<html><title>Blog</title><p>text</p></html>"),
            Err(ExtractError::NoMedia(_))
        ));
    }

    #[test]
    fn hosts_that_count_as_one() {
        let same = |a: &str, b: &str| {
            same_host(&Url::parse(a).expect("url"), &Url::parse(b).expect("url"))
        };
        assert!(same("http://site.example/a", "https://www.site.example/b"));
        assert!(same("https://WWW.site.example/a", "https://site.example/a"));
        assert!(!same("https://sho.rt/x", "https://site.example/a"));
        assert!(!same("https://m.site.example/", "https://site.example/"));
    }

    #[test]
    fn dispositions_that_say_save_me() {
        for (header, attachment) in [
            ("attachment", true),
            ("attachment; filename=\"report.html\"", true),
            ("  ATTACHMENT ;filename=report.html", true),
            ("Attachment\t; filename*=UTF-8''r%C3%A9sum%C3%A9.html", true),
            ("attachment filename=report.html", true),
            ("inline", false),
            ("inline; filename=\"attachment\"", false),
            ("inline; filename=\"a; attachment\"", false),
            ("filename=\"attachment\"", false),
            ("attachments", false),
            ("form-data; name=attachment", false),
            ("; attachment", false),
            ("", false),
        ] {
            assert_eq!(is_attachment(header.as_bytes()), attachment, "{header:?}");
        }
        // A name that isn't ASCII must not hide the type.
        assert!(is_attachment(b"attachment; filename=\"r\xe9sum\xe9.html\""));
    }

    #[test]
    fn direct_links() {
        let url = Url::parse("https://cdn.example/files/clip.mp4").expect("url");
        let m = direct(&url, "application/octet-stream", Some(1234));
        assert_eq!(m.title, "clip");
        assert_eq!(m.formats[0].filesize, Some(1234));
        let url = Url::parse("https://cdn.example/play").expect("url");
        let m = direct(&url, "application/vnd.apple.mpegurl", Some(99));
        assert_eq!(m.formats[0].protocol, Protocol::Hls);
        assert_eq!(m.formats[0].filesize, None);
    }

    #[test]
    fn audio_types_are_audio_only() {
        for (link, mime, ext) in [
            ("https://cdn.example/a.webm", "audio/webm", "webm"),
            (
                "https://cdn.example/play",
                "audio/webm; codecs=opus",
                "webm",
            ),
            ("https://cdn.example/play", "audio/x-anything", "mp3"),
        ] {
            let f = &direct(&Url::parse(link).expect("url"), mime, None).formats[0];
            assert_eq!((f.kind, f.ext.as_str()), (FormatKind::AudioOnly, ext));
        }
        let m = media_of(
            r#"<audio><source src="/a.webm" type="audio/webm"></audio>
               <video><source src="/v.webm" type="video/webm"></video>"#,
        );
        assert_eq!(m.formats[0].kind, FormatKind::AudioOnly);
        assert_eq!(m.formats[1].kind, FormatKind::Muxed);
    }
}
