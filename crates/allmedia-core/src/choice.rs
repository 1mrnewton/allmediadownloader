//! What a job that waits for its user's choice has to offer.

use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use allmedia_engine::{Engine, SourceRequest};
use allmedia_extract::{Selector, types::MediaInfo};
use tokio::sync::Mutex;

use crate::{Failure, Inspection, media::Media, pick::Playlists};

/// How long an extraction is good to choose from. The links in it expire
/// and the list may change, so an older one is made again.
const FRESH: Duration = Duration::from_secs(5 * 60);

/// The media a waiting job's page offered, kept in memory. Clones share it,
/// so a look in a task of its own fills in what the actor holds.
#[derive(Clone, Default)]
pub(crate) struct Offer(Arc<Mutex<Option<Seen>>>);

struct Seen {
    info: Arc<MediaInfo>,
    /// The playlists of its streams that have been read.
    playlists: Playlists,
    fresh_until: Instant,
}

impl Seen {
    fn now(info: Arc<MediaInfo>, playlists: Playlists) -> Self {
        Self {
            info,
            playlists,
            fresh_until: Instant::now() + FRESH,
        }
    }
}

impl Offer {
    pub(crate) fn new(info: MediaInfo) -> Self {
        Self(Arc::new(Mutex::new(Some(Seen::now(
            Arc::new(info),
            Playlists::default(),
        )))))
    }

    /// The media last seen, however long ago, and what is known about its
    /// streams. `None` if there is none, or if the page is being looked at
    /// right now.
    pub(crate) fn last_seen(&self) -> Option<(Arc<MediaInfo>, Playlists)> {
        let seen = self.0.try_lock().ok()?;
        let seen = seen.as_ref()?;
        Some((seen.info.clone(), seen.playlists.clone()))
    }

    /// What there is to choose, from memory or, when that is empty or too
    /// old, from another look at `link`. Callers that come while one is
    /// looking wait for its answer instead of asking the site again.
    pub(crate) async fn inspect(
        &self,
        media: &Media,
        engine: &Engine,
        link: SourceRequest,
        selector: &Selector,
    ) -> Result<Inspection, Failure> {
        let mut seen = self.0.lock().await;
        if let Some(seen) = seen.as_mut().filter(|s| Instant::now() < s.fresh_until) {
            let pick = media
                .pick(&seen.info, &mut seen.playlists, &link, selector)
                .await;
            let info = Box::new(MediaInfo::clone(&seen.info));
            return Ok(Inspection::Media { info, pick });
        }
        let mut playlists = Playlists::default();
        let looked = media
            .inspect(engine, link, &mut playlists, selector)
            .await?;
        if let Inspection::Media { info, .. } = &looked {
            *seen = Some(Seen::now(Arc::new(MediaInfo::clone(info)), playlists));
        }
        Ok(looked)
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use std::sync::atomic::{AtomicUsize, Ordering};

    use allmedia_extract::{
        BoxFuture, ExtractCx, ExtractError, Extraction, Extractor, Registry, types::Headers,
    };
    use allmedia_net::{Net, NetConfig, Url};

    use super::*;
    use crate::{CoreConfig, tools::Tools};

    /// A site whose media is titled after the number of the visit.
    #[derive(Clone, Default)]
    struct Counting(Arc<AtomicUsize>);

    fn info(url: &Url, visit: usize) -> MediaInfo {
        MediaInfo {
            extractor: "counting".into(),
            id: "1".into(),
            title: format!("visit {visit}"),
            webpage_url: url.clone(),
            uploader: None,
            description: None,
            timestamp: None,
            duration_ms: None,
            thumbnails: vec![],
            formats: vec![],
            subtitles: vec![],
            http_headers: Headers::new(),
            drm: false,
            is_live: false,
        }
    }

    impl Extractor for Counting {
        fn id(&self) -> &'static str {
            "counting"
        }
        fn matches(&self, _: &Url) -> bool {
            true
        }
        fn extract<'a>(
            &'a self,
            _: &'a ExtractCx,
            url: &'a Url,
        ) -> BoxFuture<'a, Result<Extraction, ExtractError>> {
            Box::pin(async move {
                let visit = self.0.fetch_add(1, Ordering::SeqCst) + 1;
                tokio::task::yield_now().await;
                Ok(Extraction::Media(Box::new(info(url, visit))))
            })
        }
    }

    #[tokio::test]
    async fn the_page_is_read_again_only_when_what_was_seen_is_too_old() {
        let net = Net::new(&NetConfig::default()).unwrap();
        let site = Counting::default();
        let mut registry = Registry::new();
        registry.add(site.clone());
        let engine = Engine::new(net.clone());
        let tools = Tools::new(engine.clone(), net.clone(), &CoreConfig::new("unused"));
        let media = Media::new(ExtractCx::new(net), registry, "b", tools).unwrap();
        let url = Url::parse("https://site.example/watch/1").unwrap();
        let selector = Selector::parse("b").unwrap();
        let title = async |offer: &Offer| {
            let link = SourceRequest::new(url.clone());
            match offer.inspect(&media, &engine, link, &selector).await {
                Ok(Inspection::Media { info, .. }) => info.title,
                other => panic!("{other:?}"),
            }
        };

        let offer = Offer::new(info(&url, 0));
        assert_eq!(title(&offer).await, "visit 0", "from memory");
        offer.0.lock().await.as_mut().unwrap().fresh_until = Instant::now();
        // Two ask at once: the site is asked once.
        let (a, b) = tokio::join!(title(&offer), title(&offer));
        assert_eq!((a.as_str(), b.as_str()), ("visit 1", "visit 1"));
        assert_eq!(title(&offer).await, "visit 1", "kept for the next");
        assert_eq!(offer.last_seen().unwrap().0.title, "visit 1");

        // After a restart there is nothing in memory.
        let offer = Offer::default();
        assert!(offer.last_seen().is_none());
        assert_eq!(title(&offer).await, "visit 2");
    }
}
