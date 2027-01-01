//! Finding what to download behind a link: the extractors, and the formats
//! the job takes from what they offer.

use std::{collections::HashSet, sync::Arc, time::Duration};

use allmedia_engine::{Engine, SourceRequest, UrlSource};
use allmedia_extract::{
    ExtractCx, ExtractError, Extraction, Selector,
    types::{FileInfo, Format, LeftOut, MediaInfo, Playlist, PlaylistEntry, Protocol},
};
use allmedia_media::Container;
use allmedia_net::{NetError, StatusCode, Url};
use allmedia_stream::{
    Limits, StreamError, StreamRequest,
    dash::{DashManifest, DashPlan},
};
use tracing::debug;

use crate::{
    CoreError, Failure, FailureKind, FormatPick, caught,
    cookies::Sent,
    failure::{after_a_look, shorten_links},
    list::{Item, item_gone, not_expanded},
    live::Sites,
    naming::name_of_media,
    pick::{
        ENOUGH, Offered, Pick, Pieces, Playlists, format_gone, hoped_for, is_whole_manifest,
        unlisted_stream,
    },
    tools::{Kit, PartShape, Tools, ext_of},
    torrents::TorrentInfo,
};

/// How long to wait before a job's link that was turned away is looked at
/// again. A link that is dead costs four requests and three and a half seconds.
pub(crate) const LOOK_WAITS: [Duration; 3] = [
    Duration::from_millis(500),
    Duration::from_secs(1),
    Duration::from_secs(2),
];

/// What is behind a link, as [`crate::CoreHandle::inspect`] found it.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum Inspection {
    /// A page with one video or audio.
    #[non_exhaustive]
    Media {
        info: Box<MediaInfo>,
        /// The format a download would take if nobody chose one, or the
        /// failure it would end in. [`crate::CoreHandle::inspect`] answers
        /// for the default quality,
        /// [`crate::CoreHandle::choices`] for the job's own if it has one.
        pick: Result<FormatPick, Failure>,
    },
    /// An ordinary file that a site shares on a page of its own.
    File(Box<FileInfo>),
    /// Several items: an album, a folder, a post with more than one video
    /// or picture.
    Playlist(Playlist),
    /// A torrent, whose files can be chosen ([`crate::Choice::Torrent`]). Only
    /// [`crate::CoreHandle::choices`] answers with it, for a job that is one.
    Torrent(Box<TorrentInfo>),
    /// A link straight to a file, as its server describes it.
    #[non_exhaustive]
    Plain {
        /// A safe filename from the server's headers or the link.
        name: String,
        /// Size in bytes, when the server says.
        size: Option<u64>,
        /// The server honours ranges: the download can use several
        /// connections and continue after a pause.
        resumable: bool,
        /// The link after redirects.
        url: Url,
    },
}

/// What a job that waits for a choice offers, as
/// [`crate::CoreHandle::offers`] found it.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum Offers {
    /// One video or audio, in one or more formats.
    #[non_exhaustive]
    Media {
        info: Box<MediaInfo>,
        /// For each of the qualities that were asked about, in their order:
        /// what [`crate::Choice::Selector`] with [`crate::selector_for`]
        /// takes, or why it can't be had.
        qualities: Vec<Result<FormatPick, Failure>>,
        /// For each of [`MediaInfo::formats`], in their order.
        formats: Vec<FormatOffer>,
    },
    /// A list: the user chooses items ([`crate::Choice::Items`]). What each of
    /// them offers is not known before its own page is read.
    Playlist(Playlist),
    /// A torrent: the user chooses files ([`crate::Choice::Torrent`]).
    Torrent(Box<TorrentInfo>),
    /// The page has changed, and the link leads to a file now. There is
    /// nothing to choose, and any [`crate::Choice::Selector`] starts it.
    File,
}

/// Whether one format can be downloaded here ([`Offers::Media`]).
///
/// A failure says why not: [`FailureKind::NeedsFfmpeg`],
/// [`FailureKind::Drm`] and so on. One about the network or the server can
/// be gone when the job is asked again.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct FormatOffer {
    /// The format by itself, a silent video without any sound:
    /// [`crate::Choice::Formats`] with its id.
    pub alone: Result<FormatPick, Failure>,
    /// A silent video together with the best sound that it can be joined
    /// with here: [`crate::Choice::Formats`] with the ids in the pick. `None`
    /// for every other format, and if the media has no sound on its own.
    pub with_sound: Option<Result<FormatPick, Failure>>,
}

/// What the core needs to find media behind links. Cheap to clone.
#[derive(Clone)]
pub(crate) struct Media {
    sites: Sites,
    selector: Arc<Selector>,
    tools: Tools,
    /// What is known of the job this is for, if its link was caught on a
    /// page.
    caught: Option<caught::Seen>,
    /// See [`crate::Waits::looks`].
    waits: [Duration; 3],
}

/// How a job chooses its format.
#[derive(Debug, Clone)]
pub(crate) struct Plan {
    /// The job's own selector, or the app's.
    pub(crate) selector: Arc<Selector>,
    /// The format an earlier run of the job chose. It is taken again,
    /// whatever the selector would say today.
    pub(crate) remembered: Option<FormatPick>,
    /// Which item of the page the job is, if the page has several and they
    /// have no links of their own.
    pub(crate) item: Option<Item>,
}

/// What a look at a job's link found.
pub(crate) struct Looked {
    /// What the page told, whether or not something can be downloaded from
    /// it: a media that is only a stream still has a title. `None`: the
    /// link is an ordinary file (looking again would find nothing new), or
    /// the look itself failed.
    pub(crate) facts: Option<Facts>,
    /// The media on the page, with all its formats. `None` where there is
    /// nothing to choose from.
    pub(crate) media: Option<Box<MediaInfo>>,
    /// The link leads to several items, and the job is none of them: it is
    /// not a download but the list of some.
    pub(crate) list: Option<Box<Playlist>>,
    pub(crate) download: Result<Download, Failure>,
    /// The look itself was refused with a status that an expired link gets
    /// (401, 403, 410).
    pub(crate) refused: bool,
}

/// What to download for a job.
pub(crate) enum Download {
    /// One file, saved as it is.
    File {
        /// Where the bytes are.
        request: SourceRequest,
        /// A filename from the media's title, or the file's own name.
        name: Option<String>,
        /// Whether an extractor found it in a page, as a video or audio. It
        /// may be protected, and the page need not say so. A file that the
        /// user has the link of is none of our business.
        is_media: bool,
    },
    /// Parts that a media backend makes one file of.
    Parts {
        /// First the picture, then the sound.
        parts: Vec<Part>,
        container: Container,
        /// A filename from the media's title.
        name: String,
    },
}

/// One format of a download that is made of parts.
pub(crate) struct Part {
    /// The format's id.
    pub(crate) format: String,
    /// Where its file or its playlist is.
    pub(crate) request: SourceRequest,
    pub(crate) shape: PartShape,
    /// What the site states, in bits per second.
    pub(crate) bandwidth: Option<u64>,
    /// Set for a format that is a track of the DASH manifest at the request.
    pub(crate) track: Option<Track>,
}

/// One track of a DASH manifest.
pub(crate) struct Track {
    pub(crate) id: String,
    /// The manifest, if it was read a moment ago.
    pub(crate) manifest: Option<DashManifest>,
}

impl Download {
    /// Where the bytes are, in the order of the parts.
    pub(crate) fn into_requests(self) -> Vec<SourceRequest> {
        match self {
            Self::File { request, .. } => vec![request],
            Self::Parts { parts, .. } => parts.into_iter().map(|part| part.request).collect(),
        }
    }
}

impl From<Failure> for Looked {
    fn from(failure: Failure) -> Self {
        Self {
            facts: None,
            media: None,
            list: None,
            download: Err(failure),
            refused: false,
        }
    }
}

/// What an extraction told about a job.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Facts {
    pub(crate) title: Option<String>,
    pub(crate) site: String,
    pub(crate) thumbnail: Option<String>,
    pub(crate) duration_ms: Option<u64>,
    /// `None` for a file a site shares, where there is nothing to choose,
    /// and for a media no format of which can be downloaded.
    pub(crate) format: Option<FormatPick>,
    /// Of that format, or of the picture and the sound together.
    pub(crate) size: Option<ExpectedSize>,
    /// The others on its page that could not be had. Their words have lost
    /// what is secret in a link: they are saved.
    pub(crate) left_out: Vec<LeftOut>,
}

impl Facts {
    /// What is known of `info` before a format is chosen.
    pub(crate) fn of(info: &MediaInfo) -> Self {
        let title = info.title.trim();
        let mut left_out = info.left_out.clone();
        for other in &mut left_out {
            other.message = shorten_links(&other.message);
        }
        Self {
            title: (!title.is_empty()).then(|| title.to_owned()),
            site: info.extractor.clone(),
            thumbnail: info.best_thumbnail().map(|t| t.url.to_string()),
            duration_ms: info.duration_ms,
            format: None,
            size: None,
            left_out,
        }
    }
}

/// What the site says the size of a download will be
/// ([`crate::JobDetails::expected_size`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct ExpectedSize {
    pub bytes: u64,
    /// Worked out from what the site says of the quality and the length.
    pub is_estimate: bool,
}

impl ExpectedSize {
    /// Of these formats together. `None` if nothing is known of one of them.
    fn of(formats: &[&Format], duration_ms: Option<u64>) -> Option<Self> {
        let sizes = formats.iter().map(|f| f.estimated_size(duration_ms));
        let bytes = sizes.reduce(|sum, size| sum?.checked_add(size?))??;
        Some(Self {
            bytes,
            is_estimate: formats.iter().any(|f| f.filesize.is_none()),
        })
    }
}

impl Media {
    /// `selector` is for the jobs without one of their own.
    pub(crate) fn new(sites: Sites, selector: Selector, tools: Tools) -> Self {
        Self {
            sites,
            selector: Arc::new(selector),
            tools,
            caught: None,
            waits: LOOK_WAITS,
        }
    }

    /// The same with other pauses between two looks at a link.
    pub(crate) fn with_waits(mut self, waits: [Duration; 3]) -> Self {
        self.waits = waits;
        self
    }

    /// The same for a job whose link was caught on a page.
    pub(crate) fn caught(mut self, caught: Option<caught::Seen>) -> Self {
        self.caught = caught;
        self
    }

    async fn extract(&self, link: &SourceRequest) -> Result<Extraction, ExtractError> {
        let mut found = self.sites.extract(link).await;
        if let (Some(caught), Ok(found)) = (&self.caught, &mut found) {
            caught.name(found);
        }
        if let Ok(found) = &mut found {
            name_containers(found);
        }
        found
    }

    /// As [`Media::extract`], for a job. A link of no known site that is turned
    /// away with a `403` is asked again a few times, as the engine does with a
    /// file: it may lead to a server that allows a single connection and still
    /// counts the one that was closed when the job was paused. Then this look
    /// is the first to ask, and one refusal must not be the end.
    ///
    /// Not where somebody waits to see what is behind a link, and not for the
    /// known sites: a look there takes several requests, and they refuse for
    /// other reasons.
    async fn extract_patiently(&self, link: &SourceRequest) -> Result<Extraction, ExtractError> {
        let is_known = self.sites.site_of(&link.url).is_some();
        for wait in self.waits {
            let found = self.extract(link).await;
            let forbidden = match &found {
                Err(e) => matches!(
                    e.reason(),
                    ExtractError::Net(e) if e.status() == Some(StatusCode::FORBIDDEN)
                ),
                Ok(_) => false,
            };
            if is_known || !forbidden {
                return found;
            }
            debug!(?wait, "refused at first sight; looking again");
            tokio::time::sleep(wait).await;
        }
        self.extract(link).await
    }

    /// Filenames for a file, the best first: the one from its `title`, if it
    /// has that, and the one its server gives.
    pub(crate) fn names(&self, title: Option<String>, servers: &str) -> Vec<String> {
        let caught = self.caught.as_ref();
        let pages = caught.and_then(|caught| caught.file_name(servers));
        title
            .into_iter()
            .chain(pages)
            .chain([servers.to_owned()])
            .collect()
    }

    /// For whoever takes a clone from now on. A job that runs keeps its own.
    pub(crate) fn set_selector(&mut self, selector: Selector) {
        self.selector = Arc::new(selector);
    }

    /// As for the selector.
    pub(crate) fn set_tools(&mut self, tools: Tools) {
        self.tools = tools;
    }

    /// What pages are read with.
    pub(crate) fn sites(&self) -> &Sites {
        &self.sites
    }

    /// The media backends.
    pub(crate) fn tools(&self) -> &Tools {
        &self.tools
    }

    /// The app's selector, for jobs without one of their own.
    pub(crate) fn default_selector(&self) -> Arc<Selector> {
        self.selector.clone()
    }

    /// What to download for `link`: the formats `plan` chooses from the
    /// media on the page, the file a site shares there, or the link itself
    /// if it is an ordinary file. Of a page with several items it is the one
    /// that `plan` names; without a name there is no download, but a list.
    ///
    /// `read` the playlists of the chosen streams, which tell whether they
    /// can be made a file. Without that the answer is the hopeful one: for a
    /// look that only asks what there is, or where the links are now.
    pub(crate) async fn resolve(&self, link: &SourceRequest, plan: &Plan, read: bool) -> Looked {
        let (watched, sent) = Sent::of_look(link);
        let looked = match self.extract_patiently(&watched).await {
            Ok(Extraction::Media(info)) => {
                let info = match &plan.item {
                    Some(item) => item.find_beside(info),
                    None => Ok(info),
                };
                return match info {
                    Ok(info) => self.media(info, plan, link, read).await,
                    Err(e) => e.into(),
                };
            }
            Ok(Extraction::Playlist(list)) => match &plan.item {
                None => several(list),
                Some(item) => {
                    return match item.find(list.entries, &list.left_out) {
                        Ok(info) => self.media(info, plan, link, read).await,
                        Err(e) => e.into(),
                    };
                }
            },
            Ok(Extraction::File(file)) => shared_file(*file, link),
            // The registry follows these itself.
            Ok(Extraction::Redirect(url)) => {
                return Failure::from(ExtractError::RedirectLoop(url)).into();
            }
            Ok(Extraction::Embed(embed)) => {
                return Failure::from(ExtractError::RedirectLoop(embed.url().clone())).into();
            }
            Err(ExtractError::PlainFile(_)) => Looked {
                facts: None,
                media: None,
                list: None,
                download: Ok(Download::File {
                    request: link.clone(),
                    name: None,
                    is_media: false,
                }),
                refused: false,
            },
            Err(e) => {
                let refused = matches!(e.reason(), ExtractError::Net(e) if e.is_link_expired());
                return Looked {
                    refused,
                    ..sent.failed(e).into()
                };
            }
        };
        if plan.item.is_some() {
            return item_gone().into();
        }
        // The job started as one format of a media; a file or a list is not
        // that.
        match &plan.remembered {
            Some(pick) => format_gone(pick).into(),
            None => looked,
        }
    }

    /// The download `plan` chooses from `info`, the media at `link`.
    pub(crate) async fn media(
        &self,
        info: Box<MediaInfo>,
        plan: &Plan,
        link: &SourceRequest,
        read: bool,
    ) -> Looked {
        let mut facts = Facts::of(&info);
        let kit = self.tools.kit().await;
        let mut playlists = Playlists::default();
        let choose = |offered: &Offered<'_, '_>| match &plan.remembered {
            Some(remembered) => offered.same(remembered).map(|pick| pick.summary()),
            None => offered.pick(&plan.selector).map(|pick| pick.summary()),
        };
        let chosen = if read {
            settle(kit, &info, &mut playlists, link, choose).await
        } else {
            choose(&Offered::new(&info, kit, &playlists))
        };
        let download = chosen.and_then(|chosen| {
            let pick = Offered::new(&info, kit, &playlists).same(&chosen)?;
            facts.format = Some(chosen);
            facts.size = ExpectedSize::of(&pick.formats, info.duration_ms);
            Ok(download(&info, &pick, &playlists, link))
        });
        Looked {
            facts: Some(facts),
            media: Some(info).filter(|info| !is_the_link(info)),
            list: None,
            download,
            refused: false,
        }
    }

    /// Whether `info` offers anything that can be downloaded; if not, why.
    pub(crate) async fn can_choose(&self, info: &MediaInfo) -> Result<(), Failure> {
        let kit = self.tools.kit().await;
        Offered::new(info, kit, &Playlists::default()).can_choose()
    }

    /// The formats `selector` takes from `info`, the media at `link`. The
    /// playlists read for the answer are added to `playlists`.
    pub(crate) async fn pick(
        &self,
        info: &MediaInfo,
        playlists: &mut Playlists,
        link: &SourceRequest,
        selector: &Selector,
    ) -> Result<FormatPick, Failure> {
        let kit = self.tools.kit().await;
        let choose = |offered: &Offered<'_, '_>| offered.pick(selector).map(|pick| pick.summary());
        let chosen = settle(kit, info, playlists, link, choose).await;
        // Nothing is downloaded now, and the answer may be kept for long.
        playlists.drop_manifests();
        chosen
    }

    /// Everything there is to say about `info`, the media at `link`, before
    /// something of it is chosen: what each of `selectors` takes, and whether
    /// each format can be had. The playlists this needs and that are not among
    /// `playlists` yet are read and added. Whoever judges a choice with these
    /// afterwards says the same.
    ///
    /// What a selector takes is settled as for a job that runs, before
    /// anything else is asked of the servers, and the failure of one stream
    /// says nothing about what another selector takes. So a look at everything
    /// there is doesn't change what the download would have been without it.
    /// Only a server that answers 429 is left alone at once.
    pub(crate) async fn offers(
        &self,
        info: &MediaInfo,
        playlists: &mut Playlists,
        link: &SourceRequest,
        selectors: &[Selector],
    ) -> (Vec<Result<FormatPick, Failure>>, Vec<FormatOffer>) {
        let kit = self.tools.kit().await;
        let pick = |playlists: &Playlists, selector| {
            let pick = Offered::new(info, kit, playlists).pick(selector);
            pick.map(|pick| pick.summary())
        };
        // The first stream that one of the selectors takes and that has not
        // been read.
        let needed = |playlists: &Playlists| {
            let unread = selectors.iter().filter_map(|selector| {
                let taken = pick(playlists, selector).ok()?;
                let mut taken = info.formats.iter().filter(|f| taken.ids.contains(&f.id));
                taken.find(|f| playlists.lack(f))
            });
            unread.min_by_key(|f| playlists.has_failed(f))
        };
        // Those that failed at an earlier look don't stand in the way of the
        // others this time, here as there.
        let mut formats: Vec<&Format> = info.formats.iter().collect();
        formats.sort_by_key(|f| playlists.has_failed(f));
        // One more playlist can change what is taken elsewhere.
        loop {
            let mut has_read = false;
            while let Some(format) = needed(playlists) {
                read_or_note(kit, info, playlists, link, format, usize::MAX).await;
                has_read = true;
            }
            for format in &formats {
                while let Some(unsure) = unsure_of(info, kit, playlists, format) {
                    read_or_note(kit, info, playlists, link, unsure, ENOUGH).await;
                    has_read = true;
                }
            }
            if !has_read {
                break;
            }
        }
        // The answer may be kept for long.
        playlists.drop_manifests();
        let qualities = selectors.iter().map(|selector| pick(playlists, selector));
        let qualities = qualities.collect();
        let offered = Offered::new(info, kit, playlists);
        let formats = info.formats.iter().map(|format| offered.offer(format));
        (qualities, formats.collect())
    }

    /// The body behind `link`. `None` if it is longer than `most`.
    pub(crate) async fn fetch(
        &self,
        link: &SourceRequest,
        most: usize,
    ) -> Result<Option<Vec<u8>>, Failure> {
        let (watched, sent) = Sent::of_look(link);
        let cx = self.sites.cx(&watched);
        let response = cx.get(&watched.url, &[]).await;
        let mut response = response.map_err(|e| sent.failed(e))?;
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(Failure::from)? {
            body.extend_from_slice(&chunk);
            if body.len() > most {
                return Ok(None);
            }
        }
        Ok(Some(body))
    }

    /// What is behind `link`, without downloading it, and what `selector`
    /// would take of it.
    pub(crate) async fn inspect(
        &self,
        engine: &Engine,
        link: SourceRequest,
        selector: &Selector,
    ) -> Result<Inspection, Failure> {
        Ok(match self.look(engine, link.clone()).await? {
            Look::Media(info) => {
                let pick = self
                    .pick(&info, &mut Playlists::default(), &link, selector)
                    .await;
                Inspection::Media { info, pick }
            }
            Look::Other(found) => found,
        })
    }

    /// The same without a word about the formats of a media.
    pub(crate) async fn look(&self, engine: &Engine, link: SourceRequest) -> Result<Look, Failure> {
        let (watched, sent) = Sent::of_look(&link);
        let found = match (self.extract(&watched).await, &self.caught) {
            (Ok(found), Some(caught)) => Ok(caught.item_of(found)?),
            (found, _) => found,
        };
        let found = match found {
            Ok(Extraction::Media(info)) => return Ok(Look::Media(info)),
            Ok(Extraction::File(file)) => Ok(Inspection::File(file)),
            Ok(Extraction::Playlist(list)) => Ok(Inspection::Playlist(list)),
            Ok(Extraction::Redirect(url)) => Err(ExtractError::RedirectLoop(url).into()),
            Ok(Extraction::Embed(embed)) => {
                Err(ExtractError::RedirectLoop(embed.url().clone()).into())
            }
            Err(ExtractError::PlainFile(_)) => {
                let probe = engine.probe(&UrlSource(watched)).await;
                let probe = probe.map_err(|e| {
                    let were_refused = sent.were_refused(&e);
                    let mut failure = after_a_look(e);
                    failure.facts.cookies_sent = were_refused;
                    failure
                })?;
                Ok(Inspection::Plain {
                    name: probe.filename,
                    size: probe.total,
                    resumable: probe.ranges,
                    url: probe.url,
                })
            }
            Err(e) => Err(sent.failed(e)),
        };
        found.map(Look::Other)
    }
}

/// Puts right what the streams of a page say they become. An extractor knows
/// what the pieces are in at best, and what is shown of a format is the file
/// that one gets.
fn name_containers(found: &mut Extraction) {
    let put_right = |info: &mut MediaInfo| {
        let streams = info.formats.iter_mut();
        for format in streams.filter(|f| f.protocol != Protocol::Http && !is_whole_manifest(f)) {
            format.ext = ext_of(format, hoped_for(format)).to_owned();
        }
    };
    match found {
        Extraction::Media(info) => put_right(info),
        Extraction::Playlist(list) => {
            for entry in &mut list.entries {
                if let PlaylistEntry::Media(info) = entry {
                    put_right(info);
                }
            }
        }
        _ => {}
    }
}

/// What is behind a link, before anything is chosen of it.
pub(crate) enum Look {
    Media(Box<MediaInfo>),
    /// Any [`Inspection`] but that of a media.
    Other(Inspection),
}

impl std::fmt::Debug for Media {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Media")
            .field("sites", &self.sites)
            .finish_non_exhaustive()
    }
}

/// Has `choose` pick until the playlists of all the streams it takes have
/// been read: what one tells can rule the stream out, and then the choice is
/// another.
async fn settle(
    kit: &Kit,
    info: &MediaInfo,
    playlists: &mut Playlists,
    link: &SourceRequest,
    choose: impl Fn(&Offered<'_, '_>) -> Result<FormatPick, Failure>,
) -> Result<FormatPick, Failure> {
    loop {
        let chosen = choose(&Offered::new(info, kit, playlists))?;
        let taken = info.formats.iter().filter(|f| chosen.ids.contains(&f.id));
        let mut unread = taken.filter(|f| playlists.lack(f));
        let Some(format) = unread.next() else {
            return Ok(chosen);
        };
        read(kit, info, playlists, link, format).await?;
    }
}

/// Reads the playlist of `format`, a stream of `info`, or its manifest. An
/// error can be gone in a minute; what stays is noted in `playlists`.
async fn read(
    kit: &Kit,
    info: &MediaInfo,
    playlists: &mut Playlists,
    link: &SourceRequest,
    format: &Format,
) -> Result<(), StreamError> {
    let request = stream_request(format_request(info, format, link));
    if format.protocol == Protocol::Dash {
        return read_manifest(kit, info, playlists, request).await;
    }
    let pieces = read_playlist(kit, request).await?;
    playlists.add(format, pieces);
    Ok(())
}

/// A stream whose playlist has to be read before it can be said whether
/// `format` can be had, alone and with its sound.
fn unsure_of<'a>(
    info: &'a MediaInfo,
    kit: &Kit,
    playlists: &Playlists,
    format: &Format,
) -> Option<&'a Format> {
    let offered = Offered::new(info, kit, playlists);
    let offer = offered.offer(format);
    let picks = [Some(offer.alone), offer.with_sound].into_iter().flatten();
    picks.flatten().find_map(|pick| offered.unsure(&pick))
}

/// The same as [`read`] where the answer is about every format and not only
/// this one: an error is noted as well, and the others can still be had.
/// After `enough` failures, of whatever kind, its server is not asked for the
/// rest, and after a 429 at once.
async fn read_or_note(
    kit: &Kit,
    info: &MediaInfo,
    playlists: &mut Playlists,
    link: &SourceRequest,
    format: &Format,
    enough: usize,
) {
    let Err(e) = read(kit, info, playlists, link, format).await else {
        return;
    };
    let is_limited = matches!(e, StreamError::RateLimited { .. });
    let why = Failure::from(e);
    playlists.put_out_of_reach(format, why.clone());
    // One playlist that breaks off or doesn't come says as little about the
    // others as one with an error status does.
    let origin = format.url.origin();
    let there = (info.formats.iter()).filter(|f| f.url.origin() == origin);
    // The tracks of a manifest fail as one.
    let failed: HashSet<&Url> = there
        .filter(|f| playlists.why_out_of_reach(f).is_some())
        .map(|f| &f.url)
        .collect();
    let is_enough = is_limited || failed.len() >= enough;
    for other in &info.formats {
        // The tracks of a manifest have its link.
        let is_same = other.url == format.url;
        if is_same {
            playlists.note_failure(other);
        }
        let is_with_it = is_same || is_enough && other.url.origin() == origin;
        if is_with_it && playlists.lack(other) {
            playlists.put_out_of_reach(other, why.clone());
        }
    }
}

/// What the playlist of a stream says about its pieces, before one of them
/// is downloaded.
async fn read_playlist(kit: &Kit, request: StreamRequest) -> Result<Pieces, StreamError> {
    use allmedia_stream::{PackedAudio, Plan};
    match allmedia_stream::plan(&kit.net, &request, &Limits::default()).await {
        Ok(Plan::Master(_)) => Ok(Pieces::No(unlisted_stream())),
        // Not every page says that it is live.
        Ok(Plan::Media(media)) if media.is_live => Ok(Pieces::No(StreamError::Live.into())),
        Ok(Plan::Media(media)) if media.has_init => Ok(Pieces::In(Some(Container::Mp4))),
        // A format that is taken to have a picture may be sound alone: nobody
        // may have said.
        Ok(Plan::Media(media)) => Ok(Pieces::In(match media.packed_audio {
            Some(PackedAudio::Aac) => Some(Container::Aac),
            Some(PackedAudio::Mp3) => Some(Container::Mp3),
            Some(_) => None,
            None => Some(Container::Ts),
        })),
        // This can be otherwise in a minute. Another format is for good, so
        // it is not taken because of this.
        Err(StreamError::Net(e)) if !is_final(&e) => Err(StreamError::Net(e)),
        Err(e @ StreamError::RateLimited { .. }) => Err(e),
        // The link is a moment old, so a refusal is not about its age.
        Err(e) => Ok(Pieces::No(e.into())),
    }
}

/// Reads the DASH manifest at `request`, and notes what it says about each
/// format of `info` that is in it.
async fn read_manifest(
    kit: &Kit,
    info: &MediaInfo,
    playlists: &mut Playlists,
    request: StreamRequest,
) -> Result<(), StreamError> {
    let read = match DashManifest::read(&kit.net, &request, &Limits::default()).await {
        Ok(manifest) => manifest.plan().await.map(|plan| (manifest, plan)),
        Err(e) => Err(e),
    };
    let read = match read {
        // As for a playlist: this can be otherwise in a minute.
        Err(StreamError::Net(e)) if !is_final(&e) => return Err(StreamError::Net(e)),
        Err(e @ StreamError::RateLimited { .. }) => return Err(e),
        Err(e) => Err(Failure::from(e)),
        Ok(read) => Ok(read),
    };
    let tracks = (info.formats.iter())
        .filter(|f| f.protocol == Protocol::Dash && f.url == request.url)
        .filter_map(|f| Some((f, f.track.as_deref()?)));
    for (format, track) in tracks {
        let pieces = match &read {
            Ok((manifest, plan)) => pieces_of_track(manifest, plan, track),
            Err(why) => Pieces::No(why.clone()),
        };
        playlists.add(format, pieces);
    }
    if let Ok((manifest, _)) = read {
        playlists.keep(request.url, manifest);
    }
    Ok(())
}

fn pieces_of_track(manifest: &DashManifest, plan: &DashPlan, track: &str) -> Pieces {
    use allmedia_stream::Container as Of;
    // Not every page says that it is live.
    if plan.live {
        return Pieces::No(StreamError::Live.into());
    }
    let Some(found) = plan.tracks.iter().find(|found| found.id == track) else {
        // The manifest says why it is not there: DRM, mostly.
        let why = manifest.check(track).err();
        return Pieces::No(why.map_or_else(unlisted_stream, Failure::from));
    };
    match found.container {
        Of::FragmentedMp4 => Pieces::In(Some(Container::Mp4)),
        // Only of MP4 can it be told where one period ends and the next
        // begins, for the picture as for the sound.
        _ if plan.periods > 1 => Pieces::No(Failure::new(
            FailureKind::NeedsStreams,
            "this stream is made of several parts, in a format whose parts can't be joined yet",
        )),
        Of::WebM => Pieces::In(Some(Container::WebM)),
        Of::MpegTs => Pieces::In(Some(Container::Ts)),
        Of::Aac => Pieces::In(Some(Container::Aac)),
        Of::Mp3 => Pieces::In(Some(Container::Mp3)),
        _ => Pieces::In(None),
    }
}

/// The server has understood and says no.
fn is_final(e: &NetError) -> bool {
    e.status().is_some_and(|status| {
        let try_later = [StatusCode::REQUEST_TIMEOUT, StatusCode::TOO_MANY_REQUESTS];
        status.is_client_error() && !try_later.contains(&status)
    })
}

/// The request for a link the user gave. Of the headers that came with it,
/// those that were only about the request they are from stay out.
pub(crate) fn link_request(url: Url, headers: &[(String, String)]) -> SourceRequest {
    headers
        .iter()
        .filter(|(name, _)| ExtractCx::forwards(name))
        .fold(SourceRequest::new(url), |request, (name, value)| {
            request.header(name.trim(), value)
        })
}

/// Adds the headers that came with the user's link to the request for a file
/// that was found behind it, if the file is on the link's own origin (scheme,
/// host and port). What a user has for one site never goes to another because
/// a page pointed there. A header the extractor set stays as it set it.
fn add_link_headers(request: &mut SourceRequest, link: &SourceRequest) {
    if request.url.origin() != link.url.origin() {
        return;
    }
    let own = request.headers.len();
    for (name, value) in &link.headers {
        let set = request.headers[..own]
            .iter()
            .any(|(k, _)| k.trim().eq_ignore_ascii_case(name));
        if !set {
            request.headers.push((name.clone(), value.clone()));
        }
    }
}

/// A selector from its text, with the error an API caller gets.
pub(crate) fn parse_selector(text: &str) -> Result<Selector, CoreError> {
    Selector::parse(text).map_err(|e| CoreError::InvalidFormat(e.to_string()))
}

/// A list, for a job that is not an item of it.
fn several(list: Playlist) -> Looked {
    let title = list.title.as_deref().map(str::trim);
    Looked {
        facts: Some(Facts {
            title: title.filter(|t| !t.is_empty()).map(str::to_owned),
            site: list.extractor.clone(),
            ..Facts::default()
        }),
        media: None,
        download: Err(not_expanded(&list)),
        list: Some(Box::new(list)),
        refused: false,
    }
}

/// Whether the link of `info` leads straight to its one file. A video opened
/// by its own address is an ordinary file to whoever added it.
fn is_the_link(info: &MediaInfo) -> bool {
    let [format] = info.formats.as_slice() else {
        return false;
    };
    format.protocol == Protocol::Http && format.url == info.webpage_url
}

/// A file a site shares on the page at `link`: its own link, headers and
/// name.
fn shared_file(file: FileInfo, link: &SourceRequest) -> Looked {
    let mut request = SourceRequest::new(file.url).each_hop(link.each_hop.clone());
    request.headers = file.http_headers.into_iter().collect();
    add_link_headers(&mut request, link);
    let name = file.name.trim();
    Looked {
        facts: Some(Facts {
            site: file.extractor,
            ..Facts::default()
        }),
        media: None,
        list: None,
        download: Ok(Download::File {
            request,
            name: (!name.is_empty()).then(|| name.to_owned()),
            is_media: false,
        }),
        refused: false,
    }
}

/// The request for one format of `info`, the media at `link`.
fn format_request(info: &MediaInfo, format: &Format, link: &SourceRequest) -> SourceRequest {
    let mut request = SourceRequest::new(format.url.clone()).each_hop(link.each_hop.clone());
    request.headers = info
        .http_headers
        .iter()
        .chain(&format.http_headers)
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    add_link_headers(&mut request, link);
    request
}

/// The same request, for the playlist of a stream. Its credentials go with
/// the pieces and keys on the playlist's own server, and to no other.
pub(crate) fn stream_request(request: SourceRequest) -> StreamRequest {
    let mut stream = StreamRequest::new(request.url).each_hop(request.each_hop);
    stream.headers = request.headers;
    stream
}

/// The download of `pick` from `info`, the media at `link`.
fn download(
    info: &MediaInfo,
    pick: &Pick<'_>,
    playlists: &Playlists,
    link: &SourceRequest,
) -> Download {
    if let (None, [format]) = (pick.container, pick.formats.as_slice()) {
        // A link straight to a file: the server's filename is better than
        // one made up from the URL.
        let is_the_link = format.url == info.webpage_url;
        let name = (!is_the_link).then(|| name_of_media(info, &format.ext));
        return Download::File {
            request: format_request(info, format, link),
            name,
            is_media: !is_the_link,
        };
    }
    let parts = pick.formats.iter().map(|format| Part {
        format: format.id.clone(),
        request: format_request(info, format, link),
        shape: playlists.shape(format),
        bandwidth: format.tbr_kbps.map(|kbps| u64::from(kbps) * 1000),
        track: (format.track.clone())
            .filter(|_| format.protocol == Protocol::Dash)
            .map(|id| Track {
                id,
                manifest: playlists.manifest(&format.url).cloned(),
            }),
    });
    let container = pick.container.unwrap_or(Container::Mp4);
    Download::Parts {
        parts: parts.collect(),
        container,
        // No server names what is made of parts.
        name: name_of_media(info, container.extension()),
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    #[test]
    fn the_expected_size_is_that_of_all_formats_together() {
        let format = |filesize, tbr_kbps| Format {
            id: "1".into(),
            kind: allmedia_extract::types::FormatKind::VideoOnly,
            protocol: Protocol::Dash,
            url: Url::parse("https://site.example/film.mpd").unwrap(),
            track: None,
            ext: "mp4".into(),
            vcodec: None,
            acodec: None,
            width: None,
            height: None,
            fps: None,
            tbr_kbps,
            filesize,
            language: None,
            note: None,
            http_headers: Default::default(),
        };
        let of = |formats: &[Format]| {
            let size = ExpectedSize::of(&formats.iter().collect::<Vec<_>>(), Some(8000));
            size.map(|size| (size.bytes, size.is_estimate))
        };
        let (known, worked_out) = (format(Some(5000), Some(9)), format(None, Some(3)));
        assert_eq!(of(&[known.clone(), known.clone()]), Some((10_000, false)));
        let one_is = [known.clone(), worked_out];
        assert_eq!(of(&one_is), Some((8000, true)));
        assert_eq!(of(&[known, format(None, None)]), None, "a part is no size");
        let past_counting = format(Some(u64::MAX), None);
        assert_eq!(of(&[past_counting.clone(), past_counting]), None);
        assert_eq!(of(&[]), None);
    }

    #[test]
    fn link_headers_join_a_request_to_the_links_origin() {
        let given = |list: &[(&str, &str)]| -> Vec<(String, String)> {
            list.iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect()
        };
        let link = link_request(
            Url::parse("https://site.example/watch/1").unwrap(),
            &given(&[
                ("Cookie", "a=1"),
                (" cookie", "b=2"),
                ("referer", "https://site.example/"),
                ("Host", "site.example"),
                ("Range", "bytes=5-"),
            ]),
        );
        assert_eq!(
            link.headers,
            given(&[
                ("Cookie", "a=1"),
                ("cookie", "b=2"),
                ("referer", "https://site.example/"),
            ])
        );

        let file = |url: &str| {
            let mut request = SourceRequest::new(Url::parse(url).unwrap())
                .header("Referer", "https://site.example/player");
            add_link_headers(&mut request, &link);
            request.headers
        };
        let own = ("Referer", "https://site.example/player");
        assert_eq!(
            file("https://site.example/clip.mp4"),
            given(&[own, ("Cookie", "a=1"), ("cookie", "b=2")]),
            "the extractor's own Referer stays"
        );
        for elsewhere in [
            "https://cdn.example/clip.mp4",
            "http://site.example/clip.mp4",
            "https://site.example:8443/clip.mp4",
        ] {
            assert_eq!(file(elsewhere), given(&[own]), "{elsewhere}");
        }
    }
}
