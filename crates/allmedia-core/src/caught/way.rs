//! Which of its two links a job goes for, the page's or the caught one.

use allmedia_extract::{
    ExtractError,
    types::{Playlist, PlaylistEntry},
    util::{ext_from_url, is_media_ext},
};
use allmedia_net::Url;
use allmedia_settings::{self as settings, Category, FileKind};
use tracing::info;

use super::{Caught, Decided, Seen, Way};
use crate::{
    Failure, FailureKind,
    list::{Item, none_had},
    live::Sites,
    media::{Download, Looked},
    meta::JobMeta,
    naming::name_from_path,
    task::{Internal, JobTask},
};

/// A site whose extractor has the only answer: what a player there was seen
/// to load is no way around it.
struct Final {
    extractor: &'static str,
    /// Where it has players, without a leading `www.`. It holds on those of
    /// its pages, too, which the extractor does not know.
    pages: &'static [&'static str],
    /// The domain that its players load from.
    media: &'static str,
}

const FINAL: &[Final] = &[Final {
    extractor: "youtube",
    // Not `studio.`, where people download the videos that are their own.
    pages: &[
        "youtube.com",
        "m.youtube.com",
        "music.youtube.com",
        "youtube-nocookie.com",
    ],
    media: "googlevideo.com",
}];

impl Final {
    /// Whether `link` was caught on `page`, which the extractor `by` claims,
    /// and is the site's own. Its pages have links to everywhere else, too: a
    /// file that somebody downloads from there has nothing to do with its
    /// videos.
    fn has(&self, page: &Url, by: Option<&str>, link: &Url) -> bool {
        (by == Some(self.extractor) || self.is_page(page)) && self.is_own(link)
    }

    fn is_page(&self, url: &Url) -> bool {
        let host = url.host_str().unwrap_or_default();
        self.pages.contains(&host.trim_start_matches("www."))
    }

    /// Whether the link is one of its pages, or of its media.
    fn is_own(&self, link: &Url) -> bool {
        let sub = link.host_str().and_then(|h| h.strip_suffix(self.media));
        self.is_page(link) || sub.is_some_and(|sub| sub.is_empty() || sub.ends_with('.'))
    }
}

/// Whether the link is a page or a media of a site whose extractor has the
/// only answer. The browser is not asked for another.
pub(crate) fn has_final_answer(link: &Url) -> bool {
    FINAL.iter().any(|site| site.is_own(link))
}

/// How the page of a caught link is read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Reading {
    /// The caught link is there if the page has nothing.
    First,
    /// What it says holds.
    Only,
    /// Not at all, because no extractor knows it, and the caught link is no
    /// way either.
    Neither,
}

impl JobTask {
    /// What to download for the job. For one that was caught on a page this
    /// settles which of its links that is about: from here on `link`, `plan`
    /// and `media` are those of the way it goes.
    pub(crate) async fn look(&mut self, read: bool) -> Looked {
        let Some(caught) = self.caught.take() else {
            return self.media.resolve(&self.link, &self.plan, read).await;
        };
        if let Some(looked) = self.look_at_page(&caught, read).await {
            return looked;
        }
        let title = caught.page_title().map(Seen::Link);
        self.media = self.media.clone().caught(title);
        let looked = self.media.resolve(&self.link, &self.plan, read).await;
        // One that led nowhere is no way yet: the next try asks the page
        // again.
        if caught.way.is_none() && has_found(&looked) {
            self.goes(Way::Link, None);
        }
        looked
    }

    /// What the page has for the job. `None`: the caught link it is.
    async fn look_at_page(&mut self, caught: &Caught, read: bool) -> Option<Looked> {
        let page = caught.page_request(&self.link)?;
        let reading = caught.reading(&page.url, &self.link.url, self.media.sites())?;
        if reading == Reading::Neither {
            return Some(Failure::from(ExtractError::Unsupported(page.url)).into());
        }
        let mut looked = self.media.resolve(&page, &self.plan, read).await;
        if is_no_page(&looked) {
            looked = Failure::from(ExtractError::NoMedia(page.url.clone())).into();
        }
        if let Some(why) = looked.list.as_deref().and_then(none_had) {
            looked = why.into();
        }
        if reading == Reading::First && has_nothing(&looked) {
            info!(id = %self.id, "nothing on the page; going for the link that was caught there");
            return None;
        }
        let mut item = None;
        if caught.way.is_none()
            && let Some(list) = looked.list.take()
        {
            match only_with(&list, &self.link.url) {
                Some(index) => match Item::at(&list, index) {
                    // It has a link of its own, and that is the caught one.
                    None => return None,
                    Some(it) => {
                        let info = it.find(list.entries, &list.left_out).ok()?;
                        self.plan.item = Some(it.clone());
                        looked = self.media.media(info, &self.plan, &page, read).await;
                        item = Some(it);
                    }
                },
                None => looked.list = Some(list),
            }
        }
        if caught.way.is_none() && (has_found(&looked) || is_protected(&looked)) {
            self.goes(Way::Page, item);
        }
        self.link = page;
        Some(looked)
    }

    fn goes(&self, way: Way, item: Option<Item>) {
        let _ = self.itx.send(Internal::Decided {
            id: self.id,
            generation: self.generation,
            decided: Decided { way, item },
        });
    }
}

/// The link that a run of the job would ask first: `link`, which it was added
/// with, or its page's. `None` if it would end without asking anybody.
pub(crate) fn asked_first(meta: &JobMeta, link: Url, sites: &Sites) -> Option<Url> {
    let caught = meta.caught.as_ref();
    let Some((caught, page)) = caught.and_then(|caught| Some((caught, caught.page()?))) else {
        return Some(link);
    };
    match caught.reading(&page, &link, sites) {
        Some(Reading::First | Reading::Only) => Some(page),
        Some(Reading::Neither) => None,
        None => Some(link),
    }
}

impl Caught {
    /// Whether the page is read, and what its answer counts. `None`: it is
    /// not, and the job goes for `link`.
    fn reading(&self, page: &Url, link: &Url, sites: &Sites) -> Option<Reading> {
        match self.way {
            Some(Way::Page) => return Some(Reading::Only),
            Some(Way::Link) => return None,
            None => {}
        }
        // A link to a page of a site was not caught from a player there: it
        // was chosen, or it is the player's own page in a frame. Its
        // extractor knows best what it is.
        let is_page = sites.site_of(link).is_some() && !is_media_link(link);
        if page == link || is_page {
            return None;
        }
        let site = sites.site_of(page);
        let is_final = FINAL.iter().any(|one| one.has(page, site, link));
        match (site, is_final) {
            (None, true) => Some(Reading::Neither),
            (None, false) => None,
            (Some(_), true) => Some(Reading::Only),
            (Some(_), false) => {
                (!self.wants_link && !is_other_file(link)).then_some(Reading::First)
            }
        }
    }
}

/// Whether a link ends like a media file or a stream.
fn is_media_link(link: &Url) -> bool {
    ext_from_url(link).is_some_and(|ext| is_media_ext(&ext))
}

/// Whether a link ends like a document, a picture, a program or an archive.
/// No player loads one: the user has chosen it on the page, and the page's
/// video would not be what they want.
fn is_other_file(link: &Url) -> bool {
    let Some(name) = name_from_path(link) else {
        return false;
    };
    let has_it = |one: &Category| one.matches(&name, None);
    let of = settings::standard().into_iter().find(has_it);
    of.is_some_and(|one| !matches!(one.kind, FileKind::Video | FileKind::Audio))
}

/// Whether the link led to something, whatever becomes of it.
fn has_found(looked: &Looked) -> bool {
    looked.facts.is_some() || looked.download.is_ok()
}

/// Whether the page says that its media is protected. That holds for the next
/// tries too, whatever it says then.
fn is_protected(looked: &Looked) -> bool {
    matches!(&looked.download, Err(failure) if failure.kind == FailureKind::Drm)
}

/// Whether the "page" turned out to be a file. Nobody has asked for that.
fn is_no_page(looked: &Looked) -> bool {
    looked.facts.is_none() && matches!(looked.download, Ok(Download::File { .. }))
}

/// Whether the page has no media for whoever asks without signing in: it is
/// a feed, a start page, a profile, or a post that is gone.
fn has_nothing(looked: &Looked) -> bool {
    if let Some(list) = &looked.list {
        return list.entries.is_empty();
    }
    let Err(failure) = &looked.download else {
        return false;
    };
    match failure.kind {
        FailureKind::NoMedia => true,
        // Of a media that was found these say something else, such as that
        // it is live.
        FailureKind::Unsupported | FailureKind::NotFound | FailureKind::SignInNeeded => {
            looked.facts.is_none()
        }
        // An extractor that leaves the status to speak for itself.
        FailureKind::Server => {
            looked.facts.is_none() && matches!(failure.facts.status, Some(401 | 404 | 410))
        }
        _ => false,
    }
}

/// The place of the only entry of `list` that has exactly `link`.
fn only_with(list: &Playlist, link: &Url) -> Option<usize> {
    let has_it = |entry: &PlaylistEntry| match entry {
        PlaylistEntry::Url { url, .. } => url == link,
        PlaylistEntry::Media(info) => info.formats.iter().any(|format| format.url == *link),
    };
    let mut found = (0..list.entries.len()).filter(|index| has_it(&list.entries[*index]));
    let only = found.next()?;
    found.next().is_none().then_some(only)
}
