//! `-H` on a link that no site extractor claims.
//!
//! The core sends a job's headers with the download, but looks at the link
//! first without them. A server that wants a cookie or a password then
//! refuses the look, and the download never starts. [`WithHeaders`] stands
//! in for the generic extractor and takes the headers along.

use allmedia_extract::{
    BoxFuture, ExtractCx, ExtractError, Extraction, Extractor, Generic, from_page,
};
use allmedia_net::{Url, header::CONTENT_TYPE};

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
            let headers: Vec<_> = self
                .headers
                .iter()
                .map(|(k, v)| (k.as_str(), v.as_str()))
                .collect();
            let response = cx.get(url, &headers).await?;
            let last = response.url().clone();
            let is_page = response
                .headers()
                .get(CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .is_some_and(|mime| mime.contains("html"));
            if !is_page {
                // Also for video and audio: as a plain file, the link is
                // downloaded with the headers.
                return Err(ExtractError::PlainFile(last));
            }
            if last.host() != url.host() {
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
