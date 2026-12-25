//! `-H` on a link that no site extractor claims.
//!
//! The core sends a job's headers with the download, but looks at the link
//! first without them. A server that wants a cookie or a password then
//! refuses the look, and the download never starts. [`WithHeaders`] stands
//! in for the generic extractor and takes the headers along.
//!
//! This is a stopgap: remove it when the core itself sends a job's headers
//! while it looks at the link. Until then `-H` has no effect on a link that
//! a site extractor claims, and what this file decides about a reply has to
//! stay in step with [`Generic`]. It doesn't look for DRM in manifests as
//! `Generic` does: a protected stream is refused as a stream, like any other.

use allmedia_extract::{
    BoxFuture, ExtractCx, ExtractError, Extraction, Extractor, Generic, from_page,
    types::Protocol,
    util::{ext_from_mime, ext_from_url, name_from_url, new_format, new_media, protocol_from_ext},
};
use allmedia_net::{Url, header::CONTENT_TYPE};

/// What a browser asks for when it opens a link; some servers choose between
/// a page and something else by it.
const ACCEPT: (&str, &str) = ("Accept", "text/html,application/xhtml+xml,*/*;q=0.8");

pub(crate) struct WithHeaders {
    /// The link the headers were given for. They go to no other server.
    pub(crate) link: Url,
    pub(crate) headers: Vec<(String, String)>,
}

impl Extractor for WithHeaders {
    fn id(&self) -> &'static str {
        Generic.id()
    }

    fn matches(&self, url: &Url) -> bool {
        Generic.matches(url)
    }

    fn extract<'a>(
        &'a self,
        cx: &'a ExtractCx,
        url: &'a Url,
    ) -> BoxFuture<'a, Result<Extraction, ExtractError>> {
        if url.origin() != self.link.origin() {
            return Generic.extract(cx, url);
        }
        Box::pin(async move {
            let mut headers: Vec<_> = self
                .headers
                .iter()
                .map(|(k, v)| (k.as_str(), v.as_str()))
                .collect();
            if !headers
                .iter()
                .any(|(k, _)| k.eq_ignore_ascii_case(ACCEPT.0))
            {
                headers.push(ACCEPT);
            }
            let response = cx.get(url, &headers).await?;
            let last = response.url().clone();
            let mime = response
                .headers()
                .get(CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("");
            if !mime.contains("html") {
                return match manifest_ext(&last, mime) {
                    // Not the media, only a list of its parts. The core
                    // decides what to do with a stream.
                    Some(ext) => Ok(stream(last, ext)),
                    // Also for video and audio: as a plain file, the link is
                    // downloaded with the headers.
                    None => Err(ExtractError::PlainFile(last)),
                };
            }
            if !same_host(url, &last) {
                return Ok(Extraction::Redirect(last));
            }
            let (page_url, page) = cx.read_text(response).await?;
            let mut found = from_page(&page_url, &page)?;
            if let Extraction::Media(media) = &mut found {
                for format in &mut media.formats {
                    if format.url.origin() == self.link.origin() {
                        format.http_headers.extend(self.headers.iter().cloned());
                    }
                }
            }
            Ok(found)
        })
    }
}

/// `m3u8` or `mpd` if the link or its type says this is an HLS or DASH
/// manifest. Either is enough: servers often send manifests as plain text,
/// and links to them often have no extension.
fn manifest_ext(url: &Url, mime: &str) -> Option<String> {
    let is_manifest = |ext: &String| protocol_from_ext(ext) != Protocol::Http;
    ext_from_url(url)
        .filter(is_manifest)
        .or_else(|| ext_from_mime(mime).map(str::to_owned).filter(is_manifest))
}

/// A link straight to a manifest, as media with that one format.
fn stream(url: Url, ext: String) -> Extraction {
    let format = new_format("direct", url.clone(), &ext);
    let title = name_from_url(&url);
    Extraction::Media(Box::new(new_media(
        Generic.id(),
        title.clone(),
        title,
        url,
        vec![format],
    )))
}

/// Whether both are on one host, not counting a leading `www.`: moving
/// between `site.com` and `www.site.com` is not leaving the site.
fn same_host(a: &Url, b: &Url) -> bool {
    fn host(url: &Url) -> Option<&str> {
        url.host_str().map(|h| h.strip_prefix("www.").unwrap_or(h))
    }
    host(a) == host(b)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn url(s: &str) -> Url {
        Url::parse(s).unwrap()
    }

    #[test]
    fn manifests_are_known_by_link_or_type() {
        let ext = |link: &str, mime: &str| manifest_ext(&url(link), mime);
        for (link, mime, want) in [
            ("https://x.test/a.m3u8?t=1", "text/plain", Some("m3u8")),
            ("https://x.test/a.MPD", "", Some("mpd")),
            ("https://x.test/live", "application/x-mpegURL", Some("m3u8")),
            (
                "https://x.test/live.php",
                "application/dash+xml",
                Some("mpd"),
            ),
            ("https://x.test/a.mp4", "video/mp4", None),
            ("https://x.test/a.zip", "application/zip", None),
            ("https://x.test/a", "", None),
        ] {
            assert_eq!(ext(link, mime).as_deref(), want, "{link} {mime}");
        }
    }

    #[test]
    fn www_is_the_same_site() {
        let same = |a, b| same_host(&url(a), &url(b));
        assert!(same("https://x.test/a", "https://www.x.test/b"));
        assert!(!same("https://x.test/a", "https://y.test/a"));
        assert!(!same("https://x.test/a", "https://cdn.x.test/a"));
    }
}
