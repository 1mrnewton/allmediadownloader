//! What a job that waits for its user's choice has to offer.

use std::{
    sync::{Arc, PoisonError},
    time::{Duration, Instant},
};

use allmedia_engine::{Engine, SourceRequest};
use allmedia_extract::{
    Selector,
    types::{MediaInfo, Playlist},
};
use tokio::sync::Mutex;

use crate::{
    Failure, Inspection, Offers,
    list::empty,
    media::{Look, Media},
    pick::Playlists,
};

/// How long an extraction is good to choose from. The links in it expire
/// and the list may change, so an older one is made again.
const FRESH: Duration = Duration::from_secs(5 * 60);

/// What a waiting job's page offered, kept in memory. Clones share it,
/// so a look in a task of its own fills in what the actor holds.
#[derive(Clone, Default)]
pub(crate) struct Offer(Arc<Shared>);

#[derive(Default)]
struct Shared {
    /// Locked for as long as the page, or a playlist of it, is being read.
    seen: Mutex<Option<Seen>>,
    /// What was in there last. Nobody has to wait for this one.
    last: std::sync::Mutex<Option<Offering>>,
}

struct Seen {
    what: Offering,
    fresh_until: Instant,
}

/// The answer of a look at a link.
pub(crate) struct Found<T> {
    pub(crate) what: T,
    /// A server was asked for it now. `false` for what was here already,
    /// which says nothing about the network.
    pub(crate) was_asked: bool,
}

/// What there is to choose from.
#[derive(Clone)]
pub(crate) enum Offering {
    /// The formats of a media.
    Media {
        info: Arc<MediaInfo>,
        /// The playlists of its streams that have been read.
        playlists: Playlists,
    },
    /// The items of a list.
    List(Arc<Playlist>),
    /// Nothing: the link led to something else before, and now to a file.
    File(Arc<Inspection>),
}

impl Seen {
    fn now(what: Offering) -> Self {
        Self {
            what,
            fresh_until: Instant::now() + FRESH,
        }
    }
}

impl Offer {
    pub(crate) fn media(info: MediaInfo) -> Self {
        Self::new(Offering::Media {
            info: Arc::new(info),
            playlists: Playlists::default(),
        })
    }

    pub(crate) fn list(list: Playlist) -> Self {
        Self::new(Offering::List(Arc::new(list)))
    }

    fn new(what: Offering) -> Self {
        Self(Arc::new(Shared {
            last: std::sync::Mutex::new(Some(what.clone())),
            seen: Mutex::new(Some(Seen::now(what))),
        }))
    }

    /// What was last seen, however long ago. `None` if there is nothing, or
    /// if the page is being looked at right now.
    pub(crate) fn last_seen(&self) -> Option<Offering> {
        let seen = self.0.seen.try_lock().ok()?;
        Some(seen.as_ref()?.what.clone())
    }

    /// The same while the page is being looked at too: then it is what was
    /// known before. Good enough to foretell something, and not to refuse a
    /// choice with it.
    pub(crate) fn glimpse(&self) -> Option<Offering> {
        let last = self.0.last.lock();
        last.unwrap_or_else(PoisonError::into_inner).clone()
    }

    fn note(&self, what: &Offering) {
        let last = self.0.last.lock();
        *last.unwrap_or_else(PoisonError::into_inner) = Some(what.clone());
    }

    /// What there is to choose, from memory or, when that is empty or too
    /// old, from another look at `link`. An error is why there is nothing to
    /// choose from any more.
    pub(crate) async fn inspect(
        &self,
        media: &Media,
        engine: &Engine,
        link: SourceRequest,
        selector: &Selector,
    ) -> Result<Found<Inspection>, Failure> {
        let mut seen = self.0.seen.lock().await;
        let seen = refreshed(&mut seen, media, engine, &link).await?;
        self.note(seen.what);
        let was_asked = seen.was_asked;
        let what = match seen.what {
            Offering::Media { info, playlists } => {
                let pick = media.pick(info, playlists, &link, selector).await;
                let info = Box::new(MediaInfo::clone(info));
                Inspection::Media { info, pick }
            }
            Offering::List(list) => Inspection::Playlist(Playlist::clone(list)),
            Offering::File(file) => Inspection::clone(file),
        };
        Ok(Found { what, was_asked })
    }

    /// The same with a word about each of `selectors` and every format. What
    /// it finds out for that is kept, so that a choice is judged by it.
    pub(crate) async fn offers(
        &self,
        media: &Media,
        engine: &Engine,
        link: SourceRequest,
        selectors: &[Selector],
    ) -> Result<Found<Offers>, Failure> {
        let mut seen = self.0.seen.lock().await;
        let seen = refreshed(&mut seen, media, engine, &link).await?;
        self.note(seen.what);
        let was_asked = seen.was_asked;
        let what = match seen.what {
            Offering::Media { info, playlists } => {
                let (qualities, formats) = media.offers(info, playlists, &link, selectors).await;
                let offers = Offers::Media {
                    info: Box::new(MediaInfo::clone(info)),
                    qualities,
                    formats,
                };
                // The playlists have told something since.
                self.note(seen.what);
                offers
            }
            Offering::List(list) => Offers::Playlist(Playlist::clone(list)),
            Offering::File(_) => Offers::File,
        };
        Ok(Found { what, was_asked })
    }

    /// Whether these share what they hold.
    pub(crate) fn is(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

/// What was `seen`, or, when that is nothing or too old, what another look at
/// `link` finds. Callers that come while one is looking wait for its answer
/// instead of asking the site again: it holds the lock on `seen`.
async fn refreshed<'a>(
    seen: &'a mut Option<Seen>,
    media: &Media,
    engine: &Engine,
    link: &SourceRequest,
) -> Result<Found<&'a mut Offering>, Failure> {
    let fresh = seen.take_if(|seen| Instant::now() < seen.fresh_until);
    let was_asked = fresh.is_none();
    let fresh = match fresh {
        Some(fresh) => fresh,
        None => Seen::now(look(media, engine, link).await?),
    };
    let what = &mut seen.insert(fresh).what;
    if let Offering::Media { playlists, .. } = what {
        playlists.reach_again();
    }
    Ok(Found { what, was_asked })
}

/// Fails with what a run of the job would fail with that finds nothing to ask
/// about.
async fn look(media: &Media, engine: &Engine, link: &SourceRequest) -> Result<Offering, Failure> {
    Ok(match media.look(engine, link.clone()).await? {
        Look::Media(info) => {
            media.can_choose(&info).await?;
            Offering::Media {
                info: Arc::new(*info),
                playlists: Playlists::default(),
            }
        }
        Look::Other(Inspection::Playlist(list)) if list.entries.is_empty() => return Err(empty()),
        Look::Other(Inspection::Playlist(list)) => Offering::List(Arc::new(list)),
        Look::Other(file) => Offering::File(Arc::new(file)),
    })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use std::sync::atomic::{AtomicUsize, Ordering};

    use allmedia_extract::{
        BoxFuture, ExtractCx, ExtractError, Extraction, Extractor, Registry,
        types::{Format, FormatKind, Headers, Protocol},
    };
    use allmedia_media_ffmpeg::Discovery;
    use allmedia_net::{Net, NetConfig, Url};

    use super::*;
    use crate::{live::Sites, tools::Tools};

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
            formats: vec![Format {
                id: "file".into(),
                kind: FormatKind::Muxed,
                protocol: Protocol::Http,
                url: url.join("/1.mp4").unwrap(),
                track: None,
                ext: "mp4".into(),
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
            }],
            subtitles: vec![],
            http_headers: Headers::new(),
            drm: false,
            is_live: false,
            left_out: vec![],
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
        let tools = Tools::new(engine.clone(), net.clone(), None, Discovery::new(), None);
        let sites = Sites::fixed(ExtractCx::new(net), registry);
        let media = Media::new(sites, Selector::parse("b").unwrap(), tools);
        let url = Url::parse("https://site.example/watch/1").unwrap();
        let selector = Selector::parse("b").unwrap();
        // The title, and whether the site was asked for it.
        let title = async |offer: &Offer| {
            let link = SourceRequest::new(url.clone());
            let found = offer.inspect(&media, &engine, link, &selector).await;
            let Found { what, was_asked } = found.unwrap();
            match what {
                Inspection::Media { info, .. } => (info.title, was_asked),
                other => panic!("{other:?}"),
            }
        };
        let visit = |n: usize, was_asked: bool| (format!("visit {n}"), was_asked);

        let offer = Offer::media(info(&url, 0));
        assert_eq!(title(&offer).await, visit(0, false), "from memory");
        offer.0.seen.lock().await.as_mut().unwrap().fresh_until = Instant::now();
        // Two ask at once: the site is asked once.
        let both = tokio::join!(title(&offer), title(&offer));
        assert_eq!(both, (visit(1, true), visit(1, false)));
        assert_eq!(title(&offer).await, visit(1, false), "kept for the next");
        let seen = |what: Option<Offering>| match what {
            Some(Offering::Media { info, .. }) => Some(info.title.clone()),
            _ => None,
        };
        assert_eq!(seen(offer.last_seen()).as_deref(), Some("visit 1"));
        // While somebody looks, only what was there before is known.
        let looking = offer.0.seen.lock().await;
        assert_eq!(seen(offer.last_seen()), None);
        assert_eq!(seen(offer.glimpse()).as_deref(), Some("visit 1"));
        drop(looking);

        // After a restart there is nothing in memory.
        let offer = Offer::default();
        assert!(offer.last_seen().is_none() && offer.glimpse().is_none());
        assert_eq!(title(&offer).await, visit(2, true));
    }
}
