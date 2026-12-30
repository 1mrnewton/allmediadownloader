//! A link that was caught on a page: the video a browser was playing, handed
//! over by the extension together with the page it was on.
//!
//! If the page's site has an extractor, that one knows more than the link
//! does: the best quality, the title, a link that can be found again. So the
//! page is read first (`way`), and the caught link is what remains when the
//! page has nothing to offer: a feed or a start page belongs to a site as
//! well, and is no post. Of any other page only the title and the host are
//! used (`names`).
//!
//! Which of the two links a job went for is kept with the job. From then on
//! it goes the same way: after a pause, after a restart, and when its links
//! have run out.

mod names;
mod way;

use std::{borrow::Cow, fmt, sync::Arc};

use allmedia_engine::SourceRequest;
use allmedia_extract::{Extraction, types::PlaylistEntry};
use allmedia_net::Url;
use allmedia_store::JobRecord;
use serde::{Deserialize, Serialize};

use crate::{
    AddRequest, Failure,
    list::Item,
    media::{Media, link_request},
    meta::JobMeta,
    naming::name_from_path,
};
pub(crate) use names::{PageTitle, says_nothing};
pub(crate) use way::{asked_first, has_final_answer};

/// The page a link was caught on ([`crate::AddRequest::page`]). Its `Debug`
/// output has only the host of it.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct CaughtPage {
    /// The page's link, as the browser shows it. One that is not `http` or
    /// `https` counts as not given.
    pub url: String,
    /// The page's title. It names a download whose own link says nothing
    /// (`master.m3u8`, `videoplayback`), as long as neither the server nor
    /// the site has a better name.
    pub title: Option<String>,
    /// The link itself is what the user wants, such as a file their browser
    /// was about to save, and not what a player on the page was seen to load.
    /// The page is not read then, whatever its site.
    ///
    /// Not with YouTube's own links on its pages: the extractor's answer is
    /// the only one for them. A file from elsewhere that was chosen there is
    /// taken like on any other page.
    pub wants_link: bool,
}

impl fmt::Debug for CaughtPage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CaughtPage")
            .field("url", &host_only(&self.url))
            .field("title", &self.title.as_ref().map(|_| HIDDEN))
            .field("wants_link", &self.wants_link)
            .finish()
    }
}

/// Links can have logins and tokens in them, and headers have cookies.
impl fmt::Debug for AddRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let headers = self.headers.iter().map(|(name, _)| name.as_str());
        f.debug_struct("AddRequest")
            .field("url", &host_only(&self.url))
            .field("headers", &headers.collect::<Vec<_>>())
            .field("page", &self.page)
            .field("dir", &self.dir)
            .field("filename", &self.filename)
            .field("replace", &self.replace)
            .field("paused", &self.paused)
            .field("format", &self.format)
            .field("ask", &self.ask)
            .field("expand", &self.expand)
            .finish()
    }
}

/// What stands for a text that is not shown.
const HIDDEN: &str = "…";

/// `https://site.example/…`
fn host_only(link: &str) -> String {
    let shown = web_link(link).map(|url| {
        let origin = url.origin().ascii_serialization();
        format!("{origin}/{HIDDEN}")
    });
    shown.unwrap_or_else(|| HIDDEN.to_owned())
}

/// What a job keeps of its [`CaughtPage`]. Its `Debug` output shows as little
/// as that one's.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Caught {
    /// The page's link.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    page: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    title: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    wants_link: bool,
    /// `None` until one of the links has led to something.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    way: Option<Way>,
}

impl fmt::Debug for Caught {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Caught")
            .field("page", &self.page.as_deref().map(host_only))
            .field("title", &self.title.as_ref().map(|_| HIDDEN))
            .field("wants_link", &self.wants_link)
            .field("way", &self.way)
            .finish()
    }
}

/// Which of the two links a job goes for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Way {
    /// The page's, with the extractor of its site.
    Page,
    /// The one that was caught.
    Link,
}

/// What a run has found out about the way of its job.
#[derive(Debug)]
pub(crate) struct Decided {
    way: Way,
    /// The one item of the page's list that has exactly the caught link.
    item: Option<Item>,
}

impl Caught {
    /// `None` if there is nothing in `page` that could be used.
    pub(crate) fn new(page: CaughtPage) -> Option<Self> {
        let url = web_link(&page.url);
        let title = page.title.as_deref().and_then(names::in_one_line);
        (url.is_some() || title.is_some()).then(|| Self {
            page: url.map(String::from),
            title,
            wants_link: page.wants_link,
            way: None,
        })
    }

    /// The link of the page.
    fn page(&self) -> Option<Url> {
        web_link(self.page.as_deref()?)
    }

    /// The request for the page. Of the headers of `link`, which came with
    /// the caught link and belong to its origin, it has only those that
    /// belong to its own.
    fn page_request(&self, link: &SourceRequest) -> Option<SourceRequest> {
        let url = self.page()?;
        let headers = match url.origin() == link.url.origin() {
            true => link.headers.clone(),
            false => Vec::new(),
        };
        // Saved cookies are for whatever site they are of.
        Some(SourceRequest {
            url,
            headers,
            each_hop: link.each_hop.clone(),
        })
    }

    fn page_title(&self) -> Option<PageTitle> {
        self.title.as_deref().map(PageTitle::new)
    }
}

/// The link of a job, `link`, or its page's if it goes for that.
pub(crate) fn follow(meta: &JobMeta, link: SourceRequest) -> SourceRequest {
    let caught = meta.caught.as_ref();
    let caught = caught.filter(|caught| caught.way == Some(Way::Page));
    let page = caught.and_then(|caught| caught.page_request(&link));
    page.unwrap_or(link)
}

/// The job as if it had been added with the link it goes for: what is made of
/// a list that was found on the page has its links and headers from there.
pub(crate) fn as_followed<'a>(rec: &'a JobRecord, meta: &JobMeta) -> Cow<'a, JobRecord> {
    let Some(link) = web_link(&rec.url).filter(|_| goes_for_page(meta)) else {
        return Cow::Borrowed(rec);
    };
    let followed = follow(meta, link_request(link, &rec.headers));
    let mut rec = rec.clone();
    rec.url = followed.url.into();
    rec.headers = followed.headers;
    Cow::Owned(rec)
}

/// What an item that has no link but that of its list keeps: the page of the
/// caught link, if that was the list.
pub(crate) fn of_item(list: &JobMeta) -> Option<Caught> {
    let caught = list.caught.clone();
    caught.filter(|caught| caught.way == Some(Way::Link))
}

/// The media behind a job's link, for a look at what a waiting job offers.
pub(crate) fn for_choice(media: Media, meta: &JobMeta) -> Media {
    let caught = meta.caught.as_ref().and_then(|caught| {
        Some(match caught.way? {
            Way::Page => Seen::Item(Arc::new(meta.item.clone()?)),
            Way::Link => Seen::Link(caught.page_title()?),
        })
    });
    media.caught(caught)
}

/// Keeps the way a run went. `true` if the job looks different with it.
pub(crate) fn keep(meta: &mut JobMeta, decided: Decided) -> bool {
    let Some(caught) = &mut meta.caught else {
        return false;
    };
    let is_new = caught.way != Some(decided.way);
    caught.way = Some(decided.way);
    if decided.item.is_some() {
        meta.item = decided.item;
    }
    is_new
}

/// Whether the job goes for its page, where fresh links are found by itself.
pub(crate) fn goes_for_page(meta: &JobMeta) -> bool {
    meta.caught.as_ref().and_then(|caught| caught.way) == Some(Way::Page)
}

/// The page a job was caught on, if it has a link on the web.
pub(crate) fn page(meta: &JobMeta) -> Option<Url> {
    meta.caught.as_ref()?.page()
}

/// The job has a new link, which was caught on `page`. That is the job's page
/// from now on: the old address may be gone.
pub(crate) fn moved_to(meta: &mut JobMeta, page: &CaughtPage) {
    if let (Some(caught), Some(url)) = (&mut meta.caught, web_link(&page.url)) {
        caught.page = Some(url.into());
    }
}

/// The link of the page a job was caught on.
pub(crate) fn page_link(meta: &JobMeta) -> Option<&str> {
    meta.caught.as_ref()?.page.as_deref()
}

/// The name of a job whose file has none yet, if its page has a better one
/// than its link.
pub(crate) fn row_name(rec: &JobRecord, meta: &JobMeta) -> Option<String> {
    let caught = meta.caught.as_ref()?;
    let title = caught.page_title()?;
    let link = web_link(&rec.url)?;
    let is_better = caught.way == Some(Way::Page) || names::says_nothing_of(&link);
    is_better.then(|| title.stem()).flatten()
}

/// What the file of a job that was caught on a page will probably be called,
/// before its link was looked at: enough to tell what kind of file it is. A
/// stream is saved as a video, and never under the name of its playlist.
pub(crate) fn likely_name(rec: &JobRecord, meta: &JobMeta) -> Option<String> {
    let title = meta.caught.as_ref()?.page_title();
    let end = name_from_path(&web_link(&rec.url)?);
    names::likely(title.as_ref(), end.as_deref())
}

/// `filename`, unless it only repeats the end of the link it came with. The
/// extension gives such names, and they are no wish of anybody's: the server,
/// the site and the page's title are asked before.
pub(crate) fn wish(page: Option<&CaughtPage>, link: &Url, filename: String) -> Option<String> {
    let is_repeated = page.is_some() && name_from_path(link).as_ref() == Some(&filename);
    (!is_repeated).then_some(filename)
}

/// What a [`Media`] knows of the job it is asked for.
#[derive(Clone)]
pub(crate) enum Seen {
    /// The caught link is read, and this is the title of its page.
    Link(PageTitle),
    /// The page is read, and the job is this item of it.
    Item(Arc<Item>),
}

impl Seen {
    /// Names what a link led to after its page, if it has no name of its own.
    pub(crate) fn name(&self, found: &mut Extraction) {
        if let (Self::Link(title), Extraction::Media(info)) = (self, found) {
            title.put_on(info);
        }
    }

    /// The media the job is, out of what its page has.
    pub(crate) fn item_of(&self, found: Extraction) -> Result<Extraction, Failure> {
        let Self::Item(item) = self else {
            return Ok(found);
        };
        let info = match found {
            Extraction::Media(info) => item.find(vec![PlaylistEntry::Media(info)], &[]),
            Extraction::Playlist(list) => item.find(list.entries, &list.left_out),
            other => return Ok(other),
        };
        info.map(Extraction::Media)
    }

    /// Filenames for the file of a server that calls it `servers`.
    pub(crate) fn file_name(&self, servers: &str) -> Option<String> {
        match self {
            Self::Link(title) => title.instead_of(servers),
            Self::Item(_) => None,
        }
    }
}

pub(crate) fn web_link(text: &str) -> Option<Url> {
    let url = Url::parse(text.trim()).ok()?;
    let is_web = matches!(url.scheme(), "http" | "https") && url.host_str().is_some();
    is_web.then_some(url)
}

/// One with everything in it.
#[cfg(test)]
pub(crate) fn example() -> Caught {
    Caught {
        page: Some("https://site.example/watch/1".into()),
        title: Some("Sunset".into()),
        wants_link: true,
        way: Some(Way::Page),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_request_shows_no_secrets() {
        let request = AddRequest {
            headers: vec![("Cookie".into(), "sid=s3cr3t".into())],
            page: Some(CaughtPage {
                url: "https://s3cr3t:s3cr3t@site.example/s3cr3t?a=s3cr3t".into(),
                title: Some("s3cr3t".into()),
                wants_link: true,
            }),
            ..AddRequest::new("https://s3cr3t:s3cr3t@cdn.example:81/s3cr3t.mp4?sig=s3cr3t")
        };
        let shown = format!("{request:?}");
        assert!(!shown.contains("s3cr3t"), "{shown}");
        for part in [
            "https://cdn.example:81/…",
            "https://site.example/…",
            "Cookie",
        ] {
            assert!(shown.contains(part), "{shown}");
        }

        // Nor does what the job keeps of it.
        let meta = JobMeta {
            caught: request.page.and_then(Caught::new),
            ..JobMeta::default()
        };
        let title = meta.caught.as_ref().and_then(Caught::page_title);
        let shown = format!("{meta:?} {title:?}");
        assert!(title.is_some() && !shown.contains("s3cr3t"), "{shown}");
        assert!(shown.contains("https://site.example/…"), "{shown}");

        let broken = AddRequest::new("s3cr3t\nhttps://a.example/");
        assert!(!format!("{broken:?}").contains("s3cr3t"));
    }
}
