//! Finding what to download behind a link: the extractors, and the choice of
//! one format from what they offer.

use std::sync::Arc;

use allmedia_engine::SourceRequest;
use allmedia_extract::{
    ExtractCx, ExtractError, Extraction, Registry, Selection, Selector,
    types::{FileInfo, Format, MediaInfo, Protocol},
};

use crate::{CoreError, Failure, FailureKind};

/// What the core needs to find media behind links. Cheap to clone.
#[derive(Clone)]
pub(crate) struct Media {
    cx: ExtractCx,
    registry: Registry,
    selector: Arc<Selector>,
}

impl Media {
    /// `format` is the selector from [`crate::CoreConfig::format`].
    pub(crate) fn new(cx: ExtractCx, registry: Registry, format: &str) -> Result<Self, CoreError> {
        let selector =
            Selector::parse(format).map_err(|e| CoreError::InvalidFormat(e.to_string()))?;
        Ok(Self {
            cx,
            registry,
            selector: Arc::new(selector),
        })
    }

    /// What to download for `link`: the chosen format of the media on the
    /// page, or the link itself if it's an ordinary file. Also returns a
    /// filename from the media's title.
    pub(crate) async fn resolve(
        &self,
        link: SourceRequest,
    ) -> Result<(SourceRequest, Option<String>), Failure> {
        match self.registry.extract(&self.cx, &link.url).await {
            Ok(Extraction::Media(info)) => self.pick(&info),
            Ok(Extraction::File(file)) => Ok(Self::file(*file)),
            Ok(Extraction::Playlist(_)) => Err(Failure::new(
                FailureKind::Unsupported,
                "posts with several items aren't supported yet",
            )),
            // The registry follows these itself.
            Ok(Extraction::Redirect(url)) => Err(ExtractError::RedirectLoop(url).into()),
            Err(ExtractError::PlainFile(_)) => Ok((link, None)),
            Err(e) => Err(e.into()),
        }
    }

    /// A plain file an extractor found: its own link, headers and name.
    fn file(file: FileInfo) -> (SourceRequest, Option<String>) {
        let mut source = SourceRequest::new(file.url);
        source.headers = file.http_headers.into_iter().collect();
        let name = file.name.trim();
        (source, (!name.is_empty()).then(|| name.to_owned()))
    }

    fn pick(&self, info: &MediaInfo) -> Result<(SourceRequest, Option<String>), Failure> {
        if info.drm {
            return Err(ExtractError::Drm.into());
        }
        let format = choose_format(info, &self.selector)?;
        let mut source = SourceRequest::new(format.url.clone());
        source.headers = info
            .http_headers
            .iter()
            .chain(&format.http_headers)
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        // A link straight to a file: the server's filename is better than
        // one made up from the URL.
        let name = (format.url != info.webpage_url && !info.title.trim().is_empty())
            .then(|| format!("{}.{}", info.title.trim(), format.ext));
        Ok((source, name))
    }
}

/// The format to download. Until the media backend lands, only single files
/// can be downloaded: no streams (HLS/DASH) and no merging video with audio.
fn choose_format<'a>(info: &'a MediaInfo, selector: &Selector) -> Result<&'a Format, Failure> {
    let no_match = || Failure::new(FailureKind::Other, "no format matches the chosen quality");
    let files: Vec<Format> = info
        .formats
        .iter()
        .filter(|f| f.protocol == Protocol::Http)
        .cloned()
        .collect();
    if files.is_empty() {
        return Err(if info.formats.is_empty() {
            ExtractError::NoMedia(info.webpage_url.clone()).into()
        } else {
            Failure::new(
                FailureKind::NeedsStreams,
                "this media is only offered as a stream (HLS/DASH), which isn't supported yet",
            )
        });
    }
    let single = |s: &Selector| match s.select(&files, info.duration_ms) {
        Some(Selection::Single(f)) => Some(f.id.clone()),
        _ => None,
    };
    let id = match selector.select(&files, info.duration_ms) {
        Some(Selection::Single(f)) => Some(f.id.clone()),
        // Merging needs the media backend; take the best single file.
        Some(Selection::Merge { .. }) => Selector::parse(crate::DEFAULT_FORMAT)
            .ok()
            .and_then(|s| single(&s)),
        None => None,
    }
    .ok_or_else(no_match)?;
    info.formats
        .iter()
        .find(|f| f.id == id)
        .ok_or_else(no_match)
}
