//! Which links of a page are of the same video.
//!
//! Two videos listed as qualities of one would save one of them under the
//! name of the other, so links belong together only when the page says so:
//!
//! - One place names them all: the sources of a player, the links of a
//!   JSON-LD object, or the Open Graph and Twitter tags of the page, which
//!   describe its main video.
//! - Two places share a link.
//! - A JSON-LD object has the title of the page: it is about the main video of
//!   the page, or else, if it has no link itself, about what its only player
//!   shows.
//! - The page has one of each: its main video, its only JSON-LD object and
//!   its only player are one video described in different ways. Objects
//!   without a link and players that a script fills count as well: beside one,
//!   a second is not the only one, though it may be the only one with a link.
//!
//! In doubt they stay apart. A video that is listed twice does less harm than
//! the wrong file.

use std::{
    cmp::Reverse,
    collections::{HashMap, HashSet, hash_map::Entry},
};

use allmedia_types::{Format, FormatKind, Protocol};
use serde_json::{Map, Value};
use url::{Position, Url};

use super::{
    ext_from_type, format, media_ext, names_a_file,
    stated::{Quality, names_codecs},
};
use crate::{host_matches, html, util::protocol_from_ext};

/// Where a page is, and what its relative links start from.
#[derive(Debug, Clone)]
pub(super) struct Address {
    pub(super) url: Url,
    base: Url,
    /// Files that are only a preview of what the page is about: no link of
    /// the page leads to them.
    previews: Vec<Url>,
}

impl Address {
    pub(super) fn new(url: &Url, html: &str) -> Self {
        let base = html::base(html).and_then(|base| url.join(&base).ok());
        Self {
            url: url.clone(),
            base: base
                .filter(|base| matches!(base.scheme(), "http" | "https"))
                .unwrap_or_else(|| url.clone()),
            previews: Vec::new(),
        }
    }

    pub(super) fn leave_out(&mut self, previews: Vec<Url>) {
        self.previews = previews;
    }

    fn is_preview(&self, url: &Url) -> bool {
        // Sites mix up `http` and `https` for one file.
        let file = Position::BeforeUsername..Position::AfterQuery;
        let mut previews = self.previews.iter();
        previews.any(|preview| preview[file.clone()] == url[file.clone()])
    }

    /// The address of a link on the page.
    pub(super) fn join(&self, link: &str) -> Option<Url> {
        self.base.join(link.trim()).ok()
    }

    /// Whether a link differs from the page in its query at most.
    fn is_at_path_of(&self, url: &Url) -> bool {
        self.url[..Position::AfterPath] == url[..Position::AfterPath]
    }

    /// Whether a link leads nowhere: to the page itself, or to its base, as an
    /// empty one does.
    fn is_here(&self, url: &Url) -> bool {
        is_same_page(url, &self.url) || is_same_page(url, &self.base)
    }
}

/// Where a link was found. Of files that are as good as each other, one from
/// further down in this list counts as the better one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(super) enum Source {
    OpenGraph,
    Twitter,
    JsonLd,
    Player,
    /// Anywhere on the page, such as in the settings of a player in a script.
    Loose,
}

impl Source {
    /// How the ids of its formats start.
    fn id(self) -> &'static str {
        match self {
            Self::OpenGraph => "og",
            Self::Twitter => "twitter",
            Self::JsonLd => "ld",
            Self::Player => "html",
            Self::Loose => "manifest",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Link {
    source: Source,
    url: Url,
    mime: String,
    /// The extension of the media file. `None` for a page that shows the
    /// video, or a link that says nothing of itself.
    ext: Option<String>,
    /// What the page says of the picture in this file.
    quality: Quality,
}

impl Link {
    /// A link as `page` has it. `None` if it can't lead to media.
    pub(super) fn new(
        page: &Address,
        source: Source,
        link: &str,
        mime: Option<&str>,
    ) -> Option<Self> {
        let mut url = page.join(link)?;
        if !matches!(url.scheme(), "http" | "https") {
            return None; // blob:, data:, javascript:
        }
        if page.is_preview(&url) {
            return None;
        }
        let is_page = mime.is_some_and(|m| m.contains("html"));
        // A page about a file may be called like the file, and so may the
        // player that it has for other sites.
        let own_ext = media_ext(&url).filter(|_| !(is_page && page.is_at_path_of(&url)));
        if own_ext.is_none() && page.is_here(&url) {
            return None; // Empty until a script fills it in, or `#video`.
        }
        let ext = own_ext.or_else(|| mime.and_then(ext_from_type).map(str::to_owned));
        if ext.is_some() {
            // Where to start playing (`#t=0.1`): the file is the same.
            url.set_fragment(None);
        }
        if ext.is_none() && source == Source::Player && !is_page {
            return None;
        }
        Some(Self {
            source,
            url,
            mime: mime.unwrap_or_default().to_owned(),
            ext,
            quality: Quality::default(),
        })
    }

    pub(super) fn with_quality(self, quality: Quality) -> Self {
        Self { quality, ..self }
    }

    /// Adds what another place says of the same file. `later` is as near to
    /// the file as this one or nearer: a player knows it better than the
    /// tags for other sites.
    fn join(&mut self, later: Self) {
        self.quality.join(later.quality);
        if self.mime.is_empty() || (names_codecs(&later.mime) && !names_codecs(&self.mime)) {
            self.mime = later.mime;
        }
    }

    /// A file that is no media: a document, a picture, a Flash player.
    fn is_other_file(&self) -> bool {
        self.ext.is_none() && names_a_file(&self.url)
    }
}

/// Whether a link is to the half minute of a song that Apple lets people hear
/// before they buy or subscribe. The pages of Apple Music give it as the file
/// of the song, with the length of the song.
fn is_song_clip(url: &Url) -> bool {
    let is_clip = |part: &str| part.starts_with("AudioPreview");
    host_matches(url, "itunes.apple.com")
        && url
            .path_segments()
            .is_some_and(|mut parts| parts.any(is_clip))
}

fn is_same_page(a: &Url, b: &Url) -> bool {
    let without_fragment = |url: &Url| {
        let mut url = url.clone();
        url.set_fragment(None);
        url
    };
    without_fragment(a) == without_fragment(b)
}

/// What a page says about one video, beside its links.
#[derive(Debug, Default)]
pub(super) struct About {
    /// The page's main video, which its Open Graph and Twitter tags describe.
    pub(super) is_main: bool,
    /// Its JSON-LD object has the title of the page.
    pub(super) is_titled: bool,
    /// The page has a player for it.
    pub(super) is_played: bool,
    /// Its JSON-LD objects.
    pub(super) objects: Vec<Map<String, Value>>,
    /// Its description may be of any file (`MediaObject`): without a link to
    /// media it is no video.
    pub(super) is_any_file: bool,
    /// What its player is called.
    pub(super) label: Option<String>,
    /// The picture its player shows before it starts.
    pub(super) poster: Option<Url>,
}

impl About {
    pub(super) fn join(&mut self, other: Self) {
        self.is_main |= other.is_main;
        self.is_titled |= other.is_titled;
        self.is_played |= other.is_played;
        self.is_any_file &= other.is_any_file;
        self.objects.extend(other.objects);
        self.label = self.label.take().or(other.label);
        self.poster = self.poster.take().or(other.poster);
    }
}

/// One video, or one place that names it, with its links.
#[derive(Debug, Default)]
pub(super) struct Found {
    pub(super) links: Vec<Link>,
    pub(super) about: About,
}

impl Found {
    pub(super) fn has_media(&self) -> bool {
        self.links.iter().any(|link| link.ext.is_some())
    }

    /// The file that the video is known by: the first in the place that is
    /// most its own. What the page says of its main video moves on to the
    /// next one when that is new.
    pub(super) fn own_file(&self) -> Option<&Url> {
        let files = self.links.iter().filter(|link| link.ext.is_some());
        let own = files.min_by_key(|link| match link.source {
            Source::Player => 0,
            Source::JsonLd => 1,
            Source::Twitter | Source::OpenGraph => 2,
            Source::Loose => 3,
        });
        own.map(|link| &link.url)
    }

    /// Takes out the clips of songs in Apple's shop. Says whether there is
    /// nothing else: the song itself is protected then.
    pub(super) fn leave_out_clips(&mut self) -> bool {
        let all = self.links.len();
        self.links.retain(|link| !is_song_clip(&link.url));
        all > 0 && self.links.is_empty()
    }

    /// A video, whether or not there is a link to it.
    fn is_video(&self) -> bool {
        !self.about.is_any_file || self.has_media()
    }

    /// More than a description: the page has a link to it, or a player for it.
    fn is_shown(&self) -> bool {
        self.about.is_main || self.about.is_played || !self.links.is_empty()
    }

    pub(super) fn join(&mut self, other: Self) {
        self.links.extend(other.links);
        self.about.join(other.about);
    }

    /// The media files as formats, each once, and the first page that shows
    /// the video.
    ///
    /// They are listed worst to best: those without sound, those with both,
    /// and sound on its own, each by the size of the picture. Where the page
    /// states none, the first link of a place is the best: a browser plays
    /// the first source that it can. Ids count the links as the page has
    /// them.
    ///
    /// The selector goes by the height, and so do the limits people set. So
    /// where one file is better than another by a width or a word, each has
    /// the height that this stands for.
    pub(super) fn into_formats(mut self) -> (Vec<Format>, Option<Url>, About) {
        self.links.sort_by_key(|link| link.source);
        let mut page = None;
        let mut files: Vec<(Link, String)> = Vec::new();
        let mut listed: HashMap<Url, usize> = HashMap::new();
        let mut counts: HashMap<Source, usize> = HashMap::new();
        for link in self.links {
            let Some(ext) = &link.ext else {
                page.get_or_insert(link.url);
                continue;
            };
            match listed.entry(link.url.clone()) {
                Entry::Occupied(known) => files[*known.get()].0.join(link),
                Entry::Vacant(new) => {
                    new.insert(files.len());
                    let ext = ext.clone();
                    files.push((link, ext));
                }
            }
        }
        let mut formats: Vec<_> = files
            .into_iter()
            .map(|(link, ext)| {
                let quality = link.quality;
                let n = counts.entry(link.source).or_default();
                let id = format!("{}-{n}", link.source.id());
                let order = (quality.rank(), link.source, Reverse(*n));
                *n += 1;
                let mut format = format(&id, link.url, &ext, &link.mime);
                if format.kind.has_video() {
                    format.width = quality.width;
                    format.height = quality.height;
                }
                let kind = match format.kind {
                    FormatKind::VideoOnly => 0,
                    FormatKind::Muxed => 1,
                    FormatKind::AudioOnly => 2,
                };
                ((kind, order), quality, format)
            })
            .collect();
        formats.sort_by_key(|(order, ..)| *order);
        let mut pictures = formats
            .iter()
            .filter(|(.., format)| format.kind.has_video());
        let first = pictures.next().map(|(_, quality, _)| quality.rank());
        if pictures.any(|(_, quality, _)| Some(quality.rank()) != first) {
            for (_, quality, format) in &mut formats {
                if format.kind.has_video() {
                    format.height = quality.about_height();
                }
            }
        }
        let formats = formats.into_iter().map(|(.., format)| format).collect();
        (formats, page, self.about)
    }
}

/// The videos of a page, from the places that name them, in the same order.
/// `loose` are links from no place in particular.
///
/// Some may be without links: the page has a video there, but does not say
/// where it is.
pub(super) fn sort_out(mut places: Vec<Found>, loose: Vec<Link>) -> Vec<Found> {
    leave_out_other_files(&mut places, &loose);
    let mut videos = join_by_link(places);
    join_descriptions(&mut videos);
    add_loose(&mut videos, loose);
    videos
}

/// Leaves out documents, subtitles and the like, so that none of them counts
/// as a video, and the links of videos that lead to a Flash player. Unless
/// they are all that the page has.
fn leave_out_other_files(places: &mut Vec<Found>, loose: &[Link]) {
    let videos = places.iter().filter(|place| place.is_video());
    let mut links = videos.flat_map(|video| &video.links).chain(loose);
    if links.all(Link::is_other_file) {
        return;
    }
    for place in places.iter_mut() {
        place.links.retain(|link| !link.is_other_file());
    }
    places.retain(Found::is_video);
}

/// Joins the places that share a link to a media file. A page that shows the
/// video joins them too, unless both have media of their own: some sites give
/// all their videos the link of one player page.
fn join_by_link(places: Vec<Found>) -> Vec<Found> {
    let mut groups = Groups {
        parent: (0..places.len()).collect(),
        has_media: places.iter().map(Found::has_media).collect(),
    };
    let links = |of_media: bool| {
        places.iter().enumerate().flat_map(move |(i, place)| {
            let links = place.links.iter();
            links
                .filter(move |link| link.ext.is_some() == of_media)
                // Sites mix up `http` and `https` for one file.
                .map(move |link| (i, &link.url[Position::BeforeUsername..]))
        })
    };
    let mut media: HashMap<&str, usize> = HashMap::new();
    for (i, url) in links(true) {
        let first = *media.entry(url).or_insert(i);
        groups.join(first, i);
    }
    let mut pages: HashMap<&str, usize> = HashMap::new();
    for (i, url) in links(false) {
        if let Some(first) = media.get(url) {
            groups.join(*first, i);
            continue;
        }
        let first = *pages.entry(url).or_insert(i);
        if !(groups.has_media(first) && groups.has_media(i)) {
            groups.join(first, i);
        }
    }

    let mut videos: Vec<Option<Found>> = Vec::new();
    videos.resize_with(places.len(), || None);
    for (i, place) in places.into_iter().enumerate() {
        match &mut videos[groups.first(i)] {
            Some(video) => video.join(place),
            empty => *empty = Some(place),
        }
    }
    videos.into_iter().flatten().collect()
}

/// Places joined so far. Each group is known by its first place.
struct Groups {
    parent: Vec<usize>,
    /// Holds for the first place of a group.
    has_media: Vec<bool>,
}

impl Groups {
    fn first(&mut self, mut i: usize) -> usize {
        while self.parent[i] != i {
            self.parent[i] = self.parent[self.parent[i]];
            i = self.parent[i];
        }
        i
    }

    fn has_media(&mut self, i: usize) -> bool {
        let first = self.first(i);
        self.has_media[first]
    }

    fn join(&mut self, a: usize, b: usize) {
        let (a, b) = (self.first(a), self.first(b));
        let (first, second) = (a.min(b), a.max(b));
        self.parent[second] = first;
        self.has_media[first] |= self.has_media[second];
    }
}

/// Whether something holds for a video.
type Is = fn(&About) -> bool;

/// Joins the main video, the object that has the title of the page, the only
/// JSON-LD object and the only player, unless they are known to be of
/// different ones.
fn join_descriptions(videos: &mut Vec<Found>) {
    let is_main: Is = |about| about.is_main;
    let is_titled: Is = |about| about.is_titled;
    let is_played: Is = |about| about.is_played;
    let is_described: Is = |about| !about.objects.is_empty();
    for (one, other) in [
        (is_main, is_titled),
        (is_main, is_described),
        (is_main, is_played),
        (is_titled, is_played),
        (is_described, is_played),
    ] {
        let (Some(a), Some(b)) = (only(videos, one), only(videos, other)) else {
            continue;
        };
        let both = |is: Is| is(&videos[a].about) && is(&videos[b].about);
        // Without a link it may say the same as the other object.
        let is_namesake = videos[b].about.is_titled && videos[b].links.is_empty();
        if a == b || both(is_played) || (both(is_described) && !is_namesake) {
            continue;
        }
        // An object that says itself where its video is does not need the
        // player, which may show an advert or a preview. Only where the page
        // has no other object, the player is likely that of the same video.
        let is_only_object = only(videos, is_described) == Some(a);
        let Found { about, links } = &videos[a];
        if !about.is_main && !is_only_object && !links.is_empty() {
            continue;
        }
        let second = videos.remove(a.max(b));
        videos[a.min(b)].join(second);
    }
}

/// The only video of which this holds.
fn only(videos: &[Found], is: Is) -> Option<usize> {
    let mut found = (0..videos.len()).filter(|i| is(&videos[*i].about));
    found.next().filter(|_| found.next().is_none())
}

/// Finds the videos of the links that stand in no place of their own.
///
/// On a page with one video they are that video's. Others that the page only
/// describes, with neither a link nor a player, are most likely the related
/// ones: they do not count, unless there are too many streams for one video.
/// On a page that shows several, nothing says whose the links are, except an
/// address that differs in the extension alone, as the HLS and the DASH
/// manifest of a video often do. The others are listed as videos of their own.
fn add_loose(videos: &mut Vec<Found>, loose: Vec<Link>) {
    let mut known: HashSet<Url> = videos
        .iter()
        .flat_map(|video| video.links.iter().map(|link| link.url.clone()))
        .collect();
    let loose: Vec<Link> = loose
        .into_iter()
        .filter(|link| known.insert(link.url.clone()))
        .collect();
    if loose.is_empty() {
        return;
    }

    let mut shown = (0..videos.len()).filter(|i| videos.len() == 1 || videos[*i].is_shown());
    let (first, second) = (shown.next(), shown.next());
    let own = first.map_or(&[][..], |i| &videos[i].links);
    if second.is_none() && (videos.len() <= 1 || is_one_of_each_kind(own.iter().chain(&loose))) {
        let only = first.unwrap_or_else(|| {
            videos.push(Found::default());
            videos.len() - 1
        });
        videos[only].links.extend(loose);
        return;
    }
    let mut by_address: HashMap<String, usize> = HashMap::new();
    for (i, video) in videos.iter().enumerate() {
        for link in &video.links {
            by_address.entry(address(&link.url)).or_insert(i);
        }
    }
    for link in loose {
        match by_address.entry(address(&link.url)) {
            Entry::Occupied(video) => videos[*video.get()].links.push(link),
            Entry::Vacant(new) => {
                new.insert(videos.len());
                videos.push(Found {
                    links: vec![link],
                    ..Found::default()
                });
            }
        }
    }
}

/// Whether the streams among the links may be those of one video: an HLS and a
/// DASH manifest, but not two of a kind.
fn is_one_of_each_kind<'a>(links: impl Iterator<Item = &'a Link>) -> bool {
    let mut kinds: HashMap<&str, String> = HashMap::new();
    links
        .filter_map(|link| Some((link.ext.as_deref()?, address(&link.url))))
        .filter(|(ext, _)| protocol_from_ext(ext) != Protocol::Http)
        .all(|(kind, address)| match kinds.entry(kind) {
            Entry::Occupied(known) => *known.get() == address,
            Entry::Vacant(new) => {
                new.insert(address);
                true
            }
        })
}

/// A link without the extension of its file.
fn address(url: &Url) -> String {
    let path = url.path();
    let stem = match path.rsplit_once('.') {
        Some((stem, ext)) if !ext.contains('/') => stem,
        _ => path,
    };
    let query = url.query().unwrap_or_default();
    format!("{}{stem}?{query}", url.authority())
}
