//! The last-resort extractor: direct media links, and pages that describe
//! their media in standard markup (Open Graph, Twitter cards, JSON-LD,
//! `<video>`/`<audio>` tags) or link an HLS/DASH manifest.
//!
//! `players` finds the media elements of a page, `stated` reads what they say
//! of their files, `videos` decides which links are of the same video, `ids`
//! what each is known by, and `page` puts names and formats to them. `embed`
//! keeps what it leaves out for the page that its player is on. The requests
//! are made here, and in `looks` those that ask whether a file is there.

mod embed;
mod ids;
mod looks;
mod page;
mod players;
mod stated;
mod videos;

use allmedia_net::{NetResponse, header, is_attachment, shown};
use allmedia_types::{Format, FormatKind, MediaInfo, Protocol};
use tracing::debug;
use url::Url;

use crate::{
    BoxFuture, ExtractCx, ExtractError, Extraction, Extractor, drm,
    manifest::{self, Offer, Seen, Servers},
    util::{
        ext_from_mime, ext_from_url, is_media_ext, is_media_mime, kind_from_mime, last_segment,
        name_from_url, new_format, new_media, protocol_from_ext,
    },
};

pub use embed::Embed;
use looks::Looks;
use page::Video;
pub use page::from_page;

const ID: &str = "generic";
/// The most stream manifests read for one page, so that a page cannot send
/// us off to fetch thousands. Real pages link one to three.
const MAX_MANIFESTS: usize = 16;
/// Extensions of links that lead to web pages.
const PAGE_EXTS: &[&str] = &[
    "html", "htm", "xhtml", "shtml", "phtml", "php", "php3", "php5", "asp", "aspx", "ashx", "jsp",
    "jspx", "jsf", "do", "cgi", "cfm",
];

/// Extensions of pictures.
const PICTURE_EXTS: &[&str] = &[
    "jpg", "jpeg", "jpe", "jfif", "png", "apng", "gif", "webp", "avif", "heic", "heif", "jxl",
    "bmp", "tif", "tiff", "svg", "ico",
];
/// What to say we accept when asking for a page.
const PAGES: &str = "text/html,application/xhtml+xml,*/*;q=0.8";
/// The extension of Ogg files with a picture.
const OGG_VIDEO: &str = "ogv";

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
            let response = cx.get(url, &[("Accept", PAGES)]).await?;
            let page = match read_file(cx, url, response).await? {
                Answer::File(info) => return Ok(Extraction::Media(info)),
                Answer::Page(page) => page,
            };
            let final_url = page.url().clone();
            // Read, or let go, before anything else is asked for: a page that
            // is kept waiting keeps its place among the connections to the host.
            let page = if same_host(url, &final_url) {
                Some(cx.read_text(*page).await?)
            } else {
                drop(page);
                None
            };
            if let Some((page_url, text)) = &page
                && names_a_manifest(page_url)
                && let Some(info) = misnamed_manifest(cx, page_url, text).await?
            {
                return Ok(Extraction::Media(info));
            }
            if names_media_or_picture(url)
                && let Some(info) = ask_for_file(cx, url).await?
            {
                return Ok(Extraction::Media(info));
            }
            let Some((page_url, page)) = page else {
                // A short link to a page elsewhere: that site may have an
                // extractor of its own. If not, the registry comes back here
                // with the final link, which stays on its host.
                return Ok(Extraction::Redirect(final_url));
            };
            let (page, videos) = page::read(&page_url, &page);
            if videos.is_empty() && names_a_file(&page_url) {
                // Some servers call every file a web page.
                return Err(ExtractError::PlainFile(page_url));
            }
            let videos = read_streams(cx, &page_url, videos).await;
            page.describe(videos)
        })
    }
}

/// What a server answered with.
enum Answer {
    /// A media file or a stream.
    File(Box<MediaInfo>),
    /// A web page to read.
    Page(Box<NetResponse>),
}

/// Tells a web page from a file, in the answer to `asked`. A file that is no
/// media, or one the server wants saved, is an [`ExtractError::PlainFile`].
///
/// A media file is downloaded from `asked`, as a plain one is, also when that
/// only led to it. A redirect may set the cookie that the file is refused
/// without, or lead to a link that is good for a short time. Its name, type
/// and size are those of the file it led to.
async fn read_file(
    cx: &ExtractCx,
    asked: &Url,
    response: NetResponse,
) -> Result<Answer, ExtractError> {
    let final_url = response.url().clone();
    let mime = mime_of(&response).to_owned();
    let html_page = mime.contains("html");
    let ext_says_media = ext_from_url(&final_url).is_some_and(|e| is_media_ext(&e));
    if is_media_mime(&mime) || (!html_page && ext_says_media) {
        let mut info = direct(&final_url, &mime, response.content_length());
        if drm::is_manifest_type(&info.formats[0].ext, &mime) {
            let page = cx.read_text(response).await;
            info = direct_stream(cx, info, page).await?;
        } else {
            info.formats[0].url = asked.clone();
            info.webpage_url = asked.clone();
            if last_segment(&final_url).is_none() {
                // The address has no name, only a host. Take that of the link
                // the file is known by: compared with it, it is no title.
                info.title = asked.host_str().unwrap_or(&info.title).to_owned();
            }
            // Dropping the response stops the transfer; the accelerator
            // fetches the file itself.
        }
        return Ok(Answer::File(Box::new(info)));
    }
    if !html_page || is_to_save(&response) {
        return Err(ExtractError::PlainFile(final_url));
    }
    Ok(Answer::Page(Box::new(response)))
}

/// Asks once more for a link that ends like a picture or a media file and
/// brought a web page. Some servers show the file in a page of theirs to
/// whoever takes pages, as a browser does, and send it to everyone else.
///
/// `None` if there is only the page, or an answer that cannot be the file: a
/// message about an error, or data for a script. A manifest is text as well,
/// and servers that don't know its type call it so; there the text decides.
async fn ask_for_file(cx: &ExtractCx, url: &Url) -> Result<Option<Box<MediaInfo>>, ExtractError> {
    let response = match cx.get(url, &[("Accept", "*/*")]).await {
        Ok(response) => response,
        Err(error) => {
            debug!(url = %shown(url), %error, "no file behind the page");
            return Ok(None);
        }
    };
    if !is_to_save(&response) && !may_be_file(url, mime_of(&response)) {
        debug!(url = %shown(url), mime = mime_of(&response), "no file behind the page");
        return Ok(None);
    }
    if names_a_manifest(url) && !is_media_mime(mime_of(&response)) {
        return match cx.read_text(response).await {
            Ok((at, text)) => misnamed_manifest(cx, &at, &text).await,
            Err(error) => {
                debug!(url = %shown(url), %error, "no file behind the page");
                Ok(None)
            }
        };
    }
    Ok(match read_file(cx, url, response).await? {
        Answer::File(info) => Some(info),
        Answer::Page(_) => None,
    })
}

/// Whether an answer of this type can be the file that the link names.
fn may_be_file(url: &Url, mime: &str) -> bool {
    let essence = mime.split(';').next().unwrap_or_default().trim();
    let essence = essence.to_ascii_lowercase();
    // Said of a file whose type the server does not know, also `binary/...`,
    // or that it wants saved: `application/force-download`, `.../x-download`.
    let is_any =
        essence.is_empty() || essence.ends_with("octet-stream") || essence.ends_with("download");
    // Said of a manifest whose type it does not know.
    let is_text = essence.starts_with("text/") || essence.ends_with("xml");
    let is_page = essence.contains("html");
    is_any
        || (is_text && !is_page && names_a_manifest(url))
        || is_media_mime(&essence)
        || matches!(essence.as_str(), "application/mp4" | "application/ogg")
        // For a video it is only its poster.
        || (essence.starts_with("image/") && media_ext(url).is_none())
}

fn mime_of(response: &NetResponse) -> &str {
    let mime = response.headers().get(header::CONTENT_TYPE);
    mime.and_then(|v| v.to_str().ok()).unwrap_or_default()
}

/// Whether the server wants the answer saved, and not shown.
fn is_to_save(response: &NetResponse) -> bool {
    let disposition = response.headers().get(header::CONTENT_DISPOSITION);
    disposition.is_some_and(|v| is_attachment(v.as_bytes()))
}

/// Puts what the manifests of the videos offer in the place of the streams
/// that stand for them. A video left without formats says why. One that has
/// several links is without those that lead nowhere: a stream whose manifest is
/// not there, and a file that would be downloaded and is not there.
///
/// The best link of a video is read first, so that the limit costs the least.
///
/// Manifests can show that several videos are one: when the players of some
/// have a quality that the manifest of another lists.
async fn read_streams(cx: &ExtractCx, page: &Url, videos: Vec<Video>) -> Vec<Video> {
    // The headers the streams themselves would be fetched with.
    let headers = [("Referer".to_owned(), page::referer(page))];
    let mut seen = Seen::default();
    let mut manifests = 0;
    let mut read: Vec<(Video, Listing)> = Vec::new();
    for mut video in videos {
        let mut list = Listing::default();
        let mut named = Vec::new();
        for found in std::mem::take(&mut video.formats).into_iter().rev() {
            if found.protocol == Protocol::Http {
                list.add_file(found);
                continue;
            }
            if list.has(&found.url) {
                // One quality of a stream that is listed already.
                continue;
            }
            if let Some(i) = read.iter().position(|(_, other)| other.has(&found.url)) {
                named.push(i);
                continue;
            }
            manifests += 1;
            if manifests > MAX_MANIFESTS {
                debug!(url = %shown(&found.url), "not checked, so not offered");
                continue;
            }
            // Each is asked for as if it were the only one: a request that is
            // not repeated would lack the headers of the user's link.
            let servers = &mut Servers::default();
            let offer = manifest::read_once(cx, &found.url, &headers, &mut seen, servers).await;
            list.add_stream(found, offer);
        }
        let mut same = (0..read.len())
            .filter(|i| named.contains(i) || read[*i].1.shares_a_stream(&list))
            .collect::<Vec<_>>()
            .into_iter();
        let Some(first) = same.next() else {
            read.push((video, list));
            continue;
        };
        // From the last on, so that the others keep their places.
        let mut later: Vec<_> = same.rev().map(|i| read.remove(i)).collect();
        later.reverse();
        later.push((video, list));
        let (video, list) = &mut read[first];
        for (same_video, more) in later {
            video.join(same_video);
            list.join(more);
        }
    }
    let mut looks = Looks::default();
    let mut videos = Vec::with_capacity(read.len());
    for (mut video, list) in read {
        list.put_into(&mut video);
        let headers = manifest::borrowed(&headers);
        looks.drop_dead_files(cx, &headers, &mut video).await;
        videos.push(video);
    }
    videos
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
                let (seen, servers) = (&mut Seen::default(), &mut Servers::default());
                manifest::read_text(cx, &found.url, (url, text), &[], seen, servers).await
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

/// The stream of a manifest that the server calls something else. `None` if
/// the text is no manifest.
async fn misnamed_manifest(
    cx: &ExtractCx,
    url: &Url,
    text: &str,
) -> Result<Option<Box<MediaInfo>>, ExtractError> {
    if !drm::is_manifest(text) {
        return Ok(None);
    }
    let mime = if drm::is_hls(text) {
        "application/vnd.apple.mpegurl"
    } else {
        "application/dash+xml"
    };
    let reply = Ok((url.clone(), text.to_owned()));
    let info = direct_stream(cx, direct(url, mime, None), reply).await?;
    Ok(Some(Box::new(info)))
}

/// The formats of a page while its manifests are read.
#[derive(Default)]
struct Listing {
    /// Best to worst, in the order in which their links are read.
    formats: Vec<Format>,
    /// Manifests that are not there. For when there is nothing else.
    dead: Vec<Format>,
    duration_ms: Option<u64>,
    /// A format is not from a live stream, or not known to be.
    any_recorded: bool,
    /// Why a stream is not in the list. DRM goes before other reasons.
    refusal: Option<ExtractError>,
}

impl Listing {
    fn has(&self, url: &Url) -> bool {
        let mut known = self.formats.iter().chain(&self.dead);
        known.any(|f| f.url == *url)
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
            Err(error) if looks::is_dead(&error) => {
                debug!(url = %shown(&found.url), %error, "no manifest there");
                return self.dead.push(found);
            }
            Err(ExtractError::Net(error)) => {
                debug!(url = %shown(&found.url), %error, "manifest not read");
                return self.add_unread(found);
            }
            Err(error) => {
                debug!(url = %shown(&found.url), %error, "stream not offered");
                return page::keep_worse(&mut self.refusal, error);
            }
        };
        self.any_recorded |= !offer.is_live;
        self.duration_ms = self.duration_ms.or(offer.duration_ms);
        match offer.formats.as_slice() {
            // The link has one quality, and is that quality's own.
            [only] if offer.is_one_quality(&found.url) => self.formats.push(Format {
                ext: only.ext.clone(),
                // Of the pieces more can be told than of a tag around them.
                kind: match only.kind {
                    FormatKind::AudioOnly => only.kind,
                    _ => found.kind,
                },
                acodec: only.acodec.clone().or(found.acodec),
                ..found
            }),
            // The page may have named one of these qualities before.
            several => {
                self.formats
                    .retain(|f| !several.iter().any(|s| s.url == f.url));
                self.formats.extend(offer.formats.into_iter().rev());
            }
        }
    }

    /// Whether a stream that `other` lists is listed here.
    fn shares_a_stream(&self, other: &Self) -> bool {
        let mut streams = other.formats.iter();
        streams.any(|f| f.protocol != Protocol::Http && f.kind.has_video() && self.has(&f.url))
    }

    /// Adds what another link to the same video offers.
    fn join(&mut self, other: Self) {
        self.formats.retain(|f| !other.has(&f.url));
        self.formats.extend(other.formats);
        self.dead.extend(other.dead);
        self.duration_ms = self.duration_ms.or(other.duration_ms);
        self.any_recorded |= other.any_recorded;
        if let Some(error) = other.refusal {
            page::keep_worse(&mut self.refusal, error);
        }
    }

    /// Offers the manifests that are not there after all, like others that were
    /// not read, where the list has nothing that could be taken instead.
    fn keep_dead(&mut self) {
        let dead = std::mem::take(&mut self.dead);
        let lost: Vec<Format> = dead
            .into_iter()
            .filter(|found| !looks::has_other(&self.formats, found))
            .collect();
        lost.into_iter().for_each(|found| self.add_unread(found));
    }

    /// The formats, worst to best. Two manifests of a video may use the same
    /// ids: those of the better one stay as they are.
    fn take_formats(&mut self) -> Vec<Format> {
        let mut formats = std::mem::take(&mut self.formats);
        manifest::unique_ids(&mut formats);
        formats.reverse();
        formats
    }

    fn put_into(mut self, video: &mut Video) {
        self.keep_dead();
        video.formats = self.take_formats();
        video.duration_ms = self.duration_ms;
        video.is_live = !self.any_recorded;
        // One left out before had no streams to read.
        video.refusal = self.refusal.or(video.refusal.take());
    }

    fn into_media(mut self, mut info: MediaInfo) -> Result<MediaInfo, ExtractError> {
        self.keep_dead();
        if self.formats.is_empty() {
            return Err(match self.refusal {
                None | Some(ExtractError::NoMedia(_)) => ExtractError::NoMedia(info.webpage_url),
                Some(error) => error,
            });
        }
        info.formats = self.take_formats();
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

/// Whether the link ends like a stream manifest.
fn names_a_manifest(url: &Url) -> bool {
    drm::is_manifest_type(&ext_from_url(url).unwrap_or_default(), "")
}

/// Whether the link ends like a picture or a media file.
fn names_media_or_picture(url: &Url) -> bool {
    media_ext(url).is_some()
        || ext_from_url(url).is_some_and(|ext| PICTURE_EXTS.contains(&ext.as_str()))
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
    let ext = media_ext(url)
        .or_else(|| ext_from_type(mime).map(str::to_owned))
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

/// The extension of a link to audio, video or a stream manifest.
fn media_ext(url: &Url) -> Option<String> {
    ext_from_url(url).filter(|ext| is_media_ext(ext) || ext == OGG_VIDEO)
}

/// The extension for the type a page gives a link.
fn ext_from_type(mime: &str) -> Option<&'static str> {
    ext_from_mime(mime).or_else(|| is_ogg_video(mime).then_some(OGG_VIDEO))
}

/// Whether a type is that of Ogg video. The ending `.ogg` does not tell: most
/// such files are sound.
fn is_ogg_video(mime: &str) -> bool {
    let essence = mime.split(';').next().unwrap_or_default();
    essence.trim().eq_ignore_ascii_case("video/ogg")
}

fn format(id: &str, url: Url, ext: &str, mime: &str) -> Format {
    let kind = if is_ogg_video(mime) {
        FormatKind::Muxed
    } else {
        kind_from_mime(mime, ext)
    };
    let mut format = Format {
        kind,
        ..new_format(id, url, ext)
    };
    stated::add_codecs(&mut format, mime);
    format
}

fn media(url: &Url, title: String, formats: Vec<Format>) -> MediaInfo {
    new_media(ID, name_from_url(url), title, url.clone(), formats)
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn answers_that_can_be_the_file() {
        for (link, mime, may_be) in [
            ("a.mp4", "video/mp4", true),
            ("a.mp4", "Video/MP4; codecs=avc1", true),
            ("a.mp4", "application/mp4", true),
            ("a.mp4", "application/octet-stream", true),
            ("a.mp4", "binary/octet-stream", true),
            ("a.mp4", "", true),
            ("a.gif", "video/mp4", true),
            ("a.png", "image/webp", true),
            ("a.m3u8", "application/vnd.apple.mpegurl", true),
            ("a.mpd", "application/dash+xml", true),
            // The server wants it saved, whatever it is.
            ("a.mp4", "application/force-download", true),
            ("a.mp4", "application/x-force-download", true),
            ("a.mp3", "Application/X-Download; charset=utf-8", true),
            ("a.jpg", "application/download", true),
            ("a.mp4", "application/x-octet-stream", true),
            // It does not know the type, only that this is text or XML.
            ("a.mpd", "text/xml", true),
            ("a.mpd", "application/xml; charset=utf-8", true),
            ("a.m3u8", "text/plain; charset=utf-8", true),
            ("a.mpd?token=1", "text/plain", true),
            ("a.m3u8", "text/html", false),
            ("a.mpd", "application/xhtml+xml", false),
            ("a.mpd", "application/json", false),
            ("a.mp4", "text/xml", false),
            ("a.mp4", "image/jpeg", false),
            ("a.mp4", "application/json", false),
            ("a.webm", "text/plain; charset=utf-8", false),
            ("a.png", "application/xml", false),
            ("a.png", "text/html", false),
        ] {
            let url = Url::parse(&format!("https://x.test/{link}")).expect("url");
            assert_eq!(may_be_file(&url, mime), may_be, "{link} {mime}");
        }
    }

    #[test]
    fn direct_links() {
        let url = Url::parse("https://cdn.example/files/clip.mp4").expect("url");
        let m = direct(&url, "application/octet-stream", Some(1234));
        assert_eq!(m.title, "clip");
        assert_eq!(m.formats[0].filesize, Some(1234));
        assert!(m.http_headers.is_empty(), "it was not found on a page");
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
    }
}
