//! What the markup of a page says about its videos. No I/O.

use std::collections::{HashMap, HashSet, hash_map::Entry};

use allmedia_net::shown;
use allmedia_types::{Format, LeftOut, MediaInfo, Playlist, PlaylistEntry};
use serde_json::{Map, Value};
use tracing::debug;
use url::Url;

use super::{
    ID,
    embed::{Embed, Missing},
    ids, media,
    players::{self, Player},
    stated::Quality,
    videos::{self, About, Address, Found, Link, Source},
};
use crate::{
    ExtractError, Extraction,
    html::{self, Tag},
    manifest,
    util::{name_from_url, new_thumbnail, parse_iso_duration},
};

/// Deepest JSON-LD nesting we look into.
const MAX_JSON_DEPTH: usize = 8;
/// The most videos taken from one page. An archive with a player for every
/// episode has some hundreds.
const MAX_VIDEOS: usize = 500;
/// The most links looked at on one page.
const MAX_LINKS: usize = 2000;
/// The most characters of the page's title that are used for its videos: each
/// without a name of its own has a copy of it.
const MAX_TITLE: usize = 1000;
/// Where Open Graph links to sound.
const SOUNDS: [&str; 3] = ["og:audio:secure_url", "og:audio:url", "og:audio"];

/// Finds the media described by a page's markup. No I/O; `page_url` resolves
/// relative links.
///
/// Different videos on one page are a playlist with an entry for each.
/// Several links are formats of one video only when the page says that they
/// are: the sources of one player, the links of one JSON-LD object.
///
/// A stream is listed as found, as one format: only [`Generic`] reads its
/// manifest, lists what is in it and leaves out what is under DRM.
///
/// [`Generic`]: crate::Generic
pub fn from_page(page_url: &Url, page: &str) -> Result<Extraction, ExtractError> {
    let (page, videos) = read(page_url, page);
    page.describe(videos)
}

/// One video of a page.
#[derive(Debug)]
pub(super) struct Video {
    /// Which one it is on the page, from 1. Stays the same when others are
    /// left out.
    number: usize,
    /// What it is known by, on its own or among others. See [`ids`].
    id: String,
    /// The file that the id is made of.
    file: Option<Url>,
    about: About,
    /// A page that shows it, for when there are no formats.
    embed: Option<Url>,
    pub(super) formats: Vec<Format>,
    /// What its streams say.
    pub(super) duration_ms: Option<u64>,
    pub(super) is_live: bool,
    /// Why there are no formats, if they were left out.
    pub(super) refusal: Option<ExtractError>,
}

impl Video {
    /// Adds what the page says about a video that turned out to be this one.
    pub(super) fn join(&mut self, other: Self) {
        self.about.join(other.about);
        self.embed = self.embed.take().or(other.embed);
    }
}

/// How a video stands on its page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Standing {
    /// It is the page's only one.
    Only,
    /// The page has others, without a link to them.
    OnlyFound,
    /// There are links to others as well.
    Among,
}

/// What a page says apart from links.
#[derive(Debug)]
pub(super) struct Page {
    address: Address,
    meta: Vec<(String, String)>,
    title: Option<String>,
    /// How many more videos the page has, without a link to them.
    unlinked: usize,
}

/// Reads the markup of the page at `url`.
pub(super) fn read(url: &Url, html: &str) -> (Page, Vec<Video>) {
    let mut page = Page {
        address: Address::new(url, html),
        meta: html::meta(html),
        title: html::title(html),
        unlinked: 0,
    };
    let previews = page.previews();
    page.address.leave_out(previews);
    let address = page.address.clone();
    let loose = manifest_links(html);
    let mut places = Vec::from_iter(page.main_video());
    let mut objects = described(&address, html);
    if let Some(title) = page.og_title() {
        for object in &mut objects {
            object.about.is_titled = name(object).as_ref() == Some(&title);
        }
    }
    places.extend(objects);
    let has_media = |player: &Player| played(&address, player).has_media();
    // An element without media is a player that a script fills. A `<source>`
    // on its own is one only by what it plays.
    let mut players: Vec<Found> = players::on_page(html)
        .iter()
        .filter(|player| player.tag.is_some() || has_media(player))
        .map(|player| played(&address, player))
        .collect();
    if loose.is_empty() && !places.iter().chain(&players).any(Found::has_media) {
        // Perhaps a script writes the player into the page. Without media it
        // is a pattern for players, and none of its own.
        let mut patterns = players::with_scripts(&unescape_script(html));
        patterns.retain(has_media);
        fill(&mut players, patterns, &address);
    }
    places.extend(players);

    let mut room = MAX_LINKS;
    for place in &mut places {
        place.links.truncate(room);
        room -= place.links.len();
    }
    let loose = loose
        .iter()
        .filter_map(|link| Link::new(&address, Source::Loose, link, None))
        .take(room)
        .collect();

    let mut found = videos::sort_out(places, loose);
    let all = found.len();
    found.retain(|video| !video.links.is_empty());
    page.unlinked = all - found.len();
    if found.len() > MAX_VIDEOS {
        debug!(url = %shown(url), videos = found.len(), "too many videos on one page");
        found.truncate(MAX_VIDEOS);
    }
    let ids = ids::of_files(url, &Vec::from_iter(found.iter().map(Found::own_file)));
    let videos = (1..)
        .zip(found.into_iter().zip(ids))
        .map(|(number, (mut found, id))| {
            let file = found.own_file().cloned();
            let is_protected = found.leave_out_clips();
            let (formats, embed, about) = found.into_formats();
            Video {
                number,
                id,
                file,
                about,
                embed,
                formats,
                duration_ms: None,
                is_live: false,
                refusal: is_protected.then_some(ExtractError::Drm),
            }
        })
        .collect();
    (page, videos)
}

/// The videos that JSON-LD describes, some perhaps without a link.
fn described(page: &Address, html: &str) -> Vec<Found> {
    let mut places: Vec<Found> = Vec::new();
    // Where the first object of a node went, and what that place is called.
    // A place can hold thousands of objects: looking for the name again for
    // each of them would not end.
    let mut nodes: HashMap<String, (usize, Option<String>)> = HashMap::new();
    for object in json_ld_media(html) {
        let links = object_links(page, &object);
        let is_any_file = !has_type(&object, &["VideoObject", "AudioObject"]);
        if links.is_empty() && is_any_file {
            continue;
        }
        let key = node(page, &object);
        let place = Found {
            links,
            about: About {
                is_any_file,
                objects: vec![object],
                ..About::default()
            },
        };
        let own_name = name(&place);
        match nodes.entry(key) {
            Entry::Occupied(mut node)
                if may_be_one(node.get().1.as_deref(), own_name.as_deref()) =>
            {
                let (first, name) = node.get_mut();
                places[*first].join(place);
                *name = name.take().or(own_name);
            }
            Entry::Occupied(_) => places.push(place),
            Entry::Vacant(node) => {
                node.insert((places.len(), own_name));
                places.push(place);
            }
        }
    }
    join_namesakes(places)
}

/// Joins the descriptions without a link to the one of the same name: sites
/// describe a video once for each tool that they use. The others follow at
/// the end, except those that say nothing.
fn join_namesakes(places: Vec<Found>) -> Vec<Found> {
    let (mut videos, unlinked): (Vec<_>, Vec<_>) = places
        .into_iter()
        .partition(|place| !place.links.is_empty());
    let mut names: HashMap<String, usize> = HashMap::new();
    for (i, video) in videos.iter().enumerate() {
        if let Some(name) = name(video) {
            names.entry(name).or_insert(i);
        }
    }
    for place in unlinked {
        if let Some(name) = name(&place) {
            if let Some(first) = names.get(&name) {
                videos[*first].join(place);
                continue;
            }
            names.insert(name, videos.len());
        } else if place.about.objects.iter().all(is_reference) {
            continue;
        }
        videos.push(place);
    }
    videos
}

/// The name in the JSON-LD objects of a video.
fn name(video: &Found) -> Option<String> {
    text(&video.about.objects, "name")
}

/// An object that only mentions one that is described elsewhere.
fn is_reference(object: &Map<String, Value>) -> bool {
    object.keys().all(|key| key.starts_with('@'))
}

/// What an object is known by: its `@id`, or else all that it says.
fn node(page: &Address, object: &Map<String, Value>) -> String {
    let id = object.get("@id").and_then(Value::as_str).map(str::trim);
    // `_:b0` is a name that holds in one script only.
    match id.filter(|id| !id.is_empty() && !id.starts_with("_:")) {
        Some(id) => page.join(id).map_or_else(|| id.to_owned(), String::from),
        None => serde_json::to_string(object).unwrap_or_default(),
    }
}

/// Whether two objects with one `@id` are of one video, by their names. Some
/// sites repeat the id of the first for all their videos, which have other
/// names then.
fn may_be_one(a: Option<&str>, b: Option<&str>) -> bool {
    a.is_none() || b.is_none() || a == b
}

/// A player, with what it says of itself.
fn played(page: &Address, player: &Player) -> Found {
    let link = |tag: &Tag| Link::new(page, Source::Player, tag.attr("src")?, tag.attr("type"));
    let own = player.tag.iter().filter_map(link);
    let sources = player
        .sources
        .iter()
        .filter_map(|source| Some(link(source)?.with_quality(Quality::of_source(source))));
    let attr = |name: &str| player.tag.as_ref()?.attr(name);
    Found {
        links: own.chain(sources).collect(),
        about: About {
            is_played: true,
            label: ["title", "aria-label"]
                .into_iter()
                .find_map(|name| one_line(attr(name)?)),
            poster: attr("poster").and_then(|link| picture(page, link)),
            ..About::default()
        },
    }
}

/// The link to a picture. `None` for one that is empty, or that is no link at
/// all: `data:` holds a placeholder until a script puts the picture there.
fn picture(page: &Address, link: &str) -> Option<Url> {
    let link = Some(link.trim()).filter(|link| !link.is_empty())?;
    let url = page.join(link)?;
    matches!(url.scheme(), "http" | "https").then_some(url)
}

/// Puts the players that scripts and templates hold (`patterns`) in the place
/// of those on the page, which have no media: they are what a script fills
/// them with. Each fills one, so that no video counts as two.
fn fill(players: &mut Vec<Found>, mut patterns: Vec<Player>, page: &Address) {
    if let [only] = players.as_mut_slice() {
        // Sources are the choices of the only player, also when a script
        // writes them one by one.
        let (mut own, mut others): (Vec<_>, Vec<_>) = patterns
            .into_iter()
            .partition(|pattern| pattern.tag.is_none());
        if own.is_empty() && !others.is_empty() {
            own.push(others.remove(0));
        }
        for pattern in &own {
            only.join(played(page, pattern));
        }
        patterns = others;
    } else {
        let mut left = patterns.len();
        players.retain(|player| {
            let is_filled = left > 0 && player.links.is_empty();
            left -= usize::from(is_filled);
            !is_filled
        });
    }
    players.extend(patterns.iter().map(|pattern| played(page, pattern)));
}

/// Text on one line. `None` if there is none.
fn one_line(text: &str) -> Option<String> {
    let words: Vec<&str> = text.split_whitespace().collect();
    (!words.is_empty()).then(|| words.join(" "))
}

impl Page {
    fn get(&self, key: &str) -> Option<&str> {
        html::meta_value(&self.meta, key)
    }

    /// The video that Open Graph and Twitter cards link to.
    fn main_video(&self) -> Option<Found> {
        let link = |source, key: &str, mime: Option<&str>| {
            Link::new(&self.address, source, self.get(key)?, mime)
        };
        let side = |key: &str| self.get(key)?.parse().ok();
        let size = Quality::of_size(side("og:video:width"), side("og:video:height"));
        let og_type = self.get("og:video:type");
        let videos = ["og:video:secure_url", "og:video:url", "og:video"]
            .into_iter()
            .filter_map(|key| Some(link(Source::OpenGraph, key, og_type)?.with_quality(size)));
        let stream_type = self.get("twitter:player:stream:content_type");
        let stream = link(Source::Twitter, "twitter:player:stream", stream_type);
        let player = link(Source::Twitter, "twitter:player", Some("text/html"));
        let sounds = SOUNDS
            .into_iter()
            .filter_map(|key| link(Source::OpenGraph, key, self.get("og:audio:type")));
        let links: Vec<Link> = videos.chain(stream).chain(player).chain(sounds).collect();
        (!links.is_empty()).then(|| Found {
            links,
            about: About {
                is_main: true,
                ..About::default()
            },
        })
    }

    /// The sound that Open Graph links to where it is a preview: on the page
    /// of a song, an album or a playlist it is a short clip, for other sites
    /// to play beside their link to the page.
    fn previews(&self) -> Vec<Url> {
        let is_music = |kind: &str| {
            ["music.song", "music.album", "music.playlist"]
                .iter()
                .any(|music| kind.trim().eq_ignore_ascii_case(music))
        };
        if !self.get("og:type").is_some_and(is_music) {
            return Vec::new();
        }
        let links = SOUNDS.into_iter().filter_map(|key| self.get(key));
        links.filter_map(|link| self.address.join(link)).collect()
    }

    /// The page's media: one video, or a playlist of several. A video without
    /// formats is left out, or stands for the page that shows it. The answer
    /// says why one is not in it, unless it is no video at all.
    ///
    /// One that is left alone is no playlist of one: nobody would be asked for
    /// its quality. It says itself what became of the others. Where a page of
    /// another site stands for it, that is told there: see [`Embed`].
    pub(super) fn describe(&self, videos: Vec<Video>) -> Result<Extraction, ExtractError> {
        let mut entries = Vec::new();
        let mut missing = Vec::new();
        // How many are missing in front of the last entry.
        let mut place = 0;
        let mut refusal = None;
        let titles = self.titles(&videos);
        let standing = match videos.as_slice() {
            [_] if self.unlinked == 0 => Standing::Only,
            [_] => Standing::OnlyFound,
            _ => Standing::Among,
        };
        let main = main_one(&videos);
        for (i, (mut video, title)) in videos.into_iter().zip(titles).enumerate() {
            if !video.formats.is_empty() {
                place = missing.len();
                let info = self.media(video, title, standing, main == Some(i));
                entries.push(PlaylistEntry::Media(Box::new(info)));
            } else if let Some(error) = video.refusal.take() {
                if !matches!(error, ExtractError::NoMedia(_)) {
                    let index = entries.len() + missing.len();
                    let (reason, message) = ((&error).into(), error.to_string());
                    missing.push(Missing {
                        item: LeftOut::new(video.id, index, reason, message),
                        file: video.file,
                    });
                }
                keep_worse(&mut refusal, error);
            } else if let Some(url) = video.embed {
                // Whichever extractor knows that site takes it.
                place = missing.len();
                entries.push(PlaylistEntry::link(url));
            }
        }
        let left_out = |missing: Vec<Missing>| missing.into_iter().map(|one| one.item).collect();
        if entries.len() > 1 {
            return Ok(Extraction::Playlist(Playlist {
                extractor: ID.to_owned(),
                id: name_from_url(&self.address.url),
                title: Some(self.title()),
                webpage_url: self.address.url.clone(),
                entries,
                left_out: left_out(missing),
            }));
        }
        match entries.pop() {
            Some(PlaylistEntry::Media(mut info)) => {
                info.left_out = left_out(missing);
                Ok(Extraction::Media(info))
            }
            Some(PlaylistEntry::Url { url, .. }) if missing.is_empty() => {
                Ok(Extraction::Redirect(url))
            }
            Some(PlaylistEntry::Url { url, .. }) => {
                let embed = Embed::new(url, missing, place);
                Ok(Extraction::Embed(Box::new(embed)))
            }
            None => Err(match refusal {
                None | Some(ExtractError::NoMedia(_)) => {
                    ExtractError::NoMedia(self.address.url.clone())
                }
                Some(error) => error,
            }),
        }
    }

    fn og_title(&self) -> Option<String> {
        self.get("og:title")
            .or_else(|| self.get("twitter:title"))
            .map(str::to_owned)
    }

    /// The title of the page itself.
    fn title(&self) -> String {
        let mut title = self
            .og_title()
            .or_else(|| self.title.clone())
            .unwrap_or_else(|| name_from_url(&self.address.url));
        if let Some((end, _)) = title.char_indices().nth(MAX_TITLE) {
            title.truncate(end);
        }
        title
    }

    /// A title for each video. The page's is that of its only video. Of
    /// several, each has its own, or the page's with a number: a title that
    /// two of them share ("Video player") says nothing.
    fn titles(&self, videos: &[Video]) -> Vec<String> {
        if let ([only], 0) = (videos, self.unlinked) {
            let title = self
                .og_title()
                .or_else(|| text(&only.about.objects, "name"))
                .unwrap_or_else(|| self.title());
            return vec![title];
        }
        let own: Vec<Option<String>> = videos
            .iter()
            .map(|Video { about, .. }| {
                text(&about.objects, "name")
                    .or_else(|| about.label.clone())
                    .or_else(|| about.is_main.then(|| self.og_title())?)
            })
            .collect();
        let mut uses: HashMap<&str, usize> = HashMap::new();
        for title in own.iter().flatten() {
            *uses.entry(title).or_default() += 1;
        }
        let page = self.title();
        videos
            .iter()
            .zip(&own)
            .map(|(video, own)| match own {
                Some(title) if uses.get(title.as_str()) == Some(&1) => title.clone(),
                _ if videos.len() == 1 => page.clone(),
                _ => format!("{page} ({})", video.number),
            })
            .collect()
    }

    /// One video with all that is known of it. What the page says of itself
    /// is said of its only video, or of its main one. Where only one is found
    /// of several, it is said of that one if nothing tells them apart.
    fn media(&self, video: Video, title: String, standing: Standing, is_main: bool) -> MediaInfo {
        let Video { id, about, .. } = video;
        let is_only = standing == Standing::Only;
        let is_pages = match standing {
            Standing::Only => true,
            Standing::OnlyFound => is_main || about.objects.is_empty(),
            Standing::Among => is_main,
        };
        let page = |key: &str| self.get(key).filter(|_| is_pages);
        let object = |key: &str| text(&about.objects, key);

        let mut info = media(&self.address.url, title, video.formats);
        info.id = id;
        // Many hosts serve a file only to visitors of the page it is on.
        info.http_headers
            .insert("Referer".into(), referer(&self.address.url));
        info.is_live = video.is_live;

        let page_text = page("og:description")
            .or_else(|| page("description"))
            .map(str::to_owned);
        info.description = if is_only {
            page_text.or_else(|| object("description"))
        } else {
            object("description").or(page_text)
        };
        info.duration_ms = object("duration")
            .and_then(|d| parse_iso_duration(&d))
            .or_else(|| {
                page("og:video:duration")
                    .or_else(|| page("video:duration"))
                    .and_then(|s| s.parse::<u64>().ok())
                    .and_then(|secs| secs.checked_mul(1000))
            })
            .and_then(manifest::real_duration)
            .or(video.duration_ms);

        let objects = about.objects.iter();
        let thumbnails = objects.flat_map(|object| strings(object.get("thumbnailUrl")));
        let pictures = page("og:image")
            .or_else(|| page("twitter:image"))
            .map(str::to_owned)
            .into_iter()
            .chain(thumbnails)
            .filter_map(|link| picture(&self.address, &link))
            .chain(about.poster);
        let mut seen = HashSet::new();
        info.thumbnails = pictures
            .filter(|url| seen.insert(url.clone()))
            .map(new_thumbnail)
            .collect();
        info
    }
}

/// The video that the page is about: the one its tags link to, or else the only
/// one that has its title.
fn main_one(videos: &[Video]) -> Option<usize> {
    let linked = videos.iter().position(|video| video.about.is_main);
    linked.or_else(|| {
        let mut titled = (0..videos.len()).filter(|i| videos[*i].about.is_titled);
        titled.next().filter(|_| titled.next().is_none())
    })
}

/// Of two reasons why media is not offered, the one to tell: DRM, or else the
/// first.
pub(super) fn keep_worse(kept: &mut Option<ExtractError>, error: ExtractError) {
    if kept.is_none() || matches!(error, ExtractError::Drm) {
        *kept = Some(error);
    }
}

/// The page as a `Referer`: without the parts a browser never sends.
pub(super) fn referer(page: &Url) -> String {
    let mut page = page.clone();
    page.set_fragment(None);
    // These fail only for URLs without a host, which have no login either.
    let _ = page.set_username("");
    let _ = page.set_password(None);
    page.into()
}

/// The first text the objects have under `key`.
fn text<'a>(
    objects: impl IntoIterator<Item = &'a Map<String, Value>>,
    key: &str,
) -> Option<String> {
    objects
        .into_iter()
        .filter_map(|object| object.get(key)?.as_str())
        .map(|text| html::unescape(text).trim().to_owned())
        .find(|text| !text.is_empty())
}

/// The links of a JSON-LD media object: its own, and those of its [`PARTS`].
fn object_links(page: &Address, object: &Map<String, Value>) -> Vec<Link> {
    let mime = object.get("encodingFormat").and_then(Value::as_str);
    let link = |link: String, mime| Link::new(page, Source::JsonLd, &link, mime);
    let files = strings(object.get("contentUrl"));
    // The size is that of the file it links to. Its other encodings are
    // objects with a size of their own, and of two files it is not said
    // which one has it.
    let quality = match files.as_slice() {
        [_] => Quality::of_object(object),
        _ => Quality::default(),
    };
    let pages = strings(object.get("embedUrl")).into_iter();
    let mut links: Vec<Link> = files
        .into_iter()
        .filter_map(|file| Some(link(file, mime)?.with_quality(quality)))
        .chain(pages.filter_map(|page| link(page, Some("text/html"))))
        .collect();
    let parts = object
        .iter()
        .filter(|(key, _)| PARTS.contains(&key.as_str()))
        .flat_map(|(_, value)| match value {
            Value::Array(items) => items.as_slice(),
            one => std::slice::from_ref(one),
        })
        .filter_map(Value::as_object)
        .filter(|part| is_media_object(part));
    for part in parts {
        links.extend(object_links(page, part));
    }
    links
}

/// Properties of a media object that hold the same media in other files: its
/// encodings, and its sound on its own.
const PARTS: [&str; 4] = ["encoding", "encodings", "associatedMedia", "audio"];

fn is_media_object(object: &Map<String, Value>) -> bool {
    has_type(object, &["VideoObject", "AudioObject", "MediaObject"])
}

fn has_type(object: &Map<String, Value>, types: &[&str]) -> bool {
    strings(object.get("@type"))
        .iter()
        .any(|t| types.contains(&t.as_str()))
}

/// Every `VideoObject`, `AudioObject` or `MediaObject` in the page's JSON-LD,
/// however deeply nested (`@graph`, `video`, `mainEntity`, ...), without
/// those that are [`PARTS`] of another, or that stand in another and have no
/// link: they are part of what that says, like the `caption` of a video.
fn json_ld_media(page: &str) -> Vec<Map<String, Value>> {
    fn walk(value: &Value, depth: usize, in_media: bool, out: &mut Vec<Map<String, Value>>) {
        if depth > MAX_JSON_DEPTH {
            return;
        }
        match value {
            Value::Object(object) => {
                let is_media = is_media_object(object);
                let has_link = || {
                    ["contentUrl", "embedUrl"]
                        .iter()
                        .any(|k| object.contains_key(*k))
                };
                if is_media && (!in_media || has_link()) {
                    out.push(object.clone());
                }
                for (key, value) in object {
                    if !(is_media && PARTS.contains(&key.as_str())) {
                        walk(value, depth + 1, in_media || is_media, out);
                    }
                }
            }
            Value::Array(items) => items.iter().for_each(|v| walk(v, depth + 1, in_media, out)),
            _ => {}
        }
    }
    let mut out = Vec::new();
    for script in html::scripts(page, "application/ld+json") {
        if let Ok(value) = serde_json::from_str::<Value>(script.trim()) {
            walk(&value, 0, false, &mut out);
        }
    }
    out
}

/// A JSON string, or the strings in a JSON array.
fn strings(value: Option<&Value>) -> Vec<String> {
    match value {
        Some(Value::String(s)) => vec![s.clone()],
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(|v| v.as_str().map(str::to_owned))
            .collect(),
        _ => Vec::new(),
    }
}

/// Absolute `.m3u8`/`.mpd` links anywhere in the page, including inside
/// scripts, where some characters are often escaped.
fn manifest_links(page: &str) -> Vec<String> {
    let text = unescape_script(page);
    let mut out: Vec<String> = Vec::new();
    let mut seen = HashSet::new();
    let mut from = 0;
    while let Some(i) = text[from..].find("http") {
        let start = from + i;
        let end = text[start..]
            .find(|c: char| matches!(c, '"' | '\'' | '<' | '>' | '\\' | '`') || c.is_whitespace())
            .map_or(text.len(), |e| start + e);
        from = end.max(start + 4);
        let candidate = without_quote(&text[start..end]);
        if !(candidate.starts_with("http://") || candidate.starts_with("https://")) {
            continue;
        }
        let path = candidate.split(['?', '#']).next().unwrap_or("");
        let is_manifest = path.ends_with(".m3u8") || path.ends_with(".mpd");
        let candidate = html::unescape(candidate).into_owned();
        if is_manifest && seen.insert(candidate.clone()) {
            out.push(candidate);
        }
    }
    out
}

/// A link up to a quote written as a character reference: settings in an
/// attribute have those around their links.
fn without_quote(link: &str) -> &str {
    let quotes = ["&quot;", "&#34;", "&#39;", "&#039;", "&apos;"];
    let end = quotes.iter().filter_map(|quote| link.find(quote)).min();
    &link[..end.unwrap_or(link.len())]
}

/// Undoes the escapes that scripts have in links and in markup: `\/`, `\"`
/// and `\'`, and `\u0026` or `\x26` for `&` and its like. Text that was put
/// into a string twice has more backslashes. Others stay as they are.
fn unescape_script(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(i) = rest.find('\\') {
        out.push_str(&rest[..i]);
        let escape = rest[i..].trim_start_matches('\\');
        let code = ["u00", "x"].into_iter().find_map(|start| {
            let byte = u8::from_str_radix(escape.strip_prefix(start)?.get(..2)?, 16).ok()?;
            let is_plain = byte.is_ascii_graphic() && byte != b'\\';
            is_plain.then_some((char::from(byte), start.len() + 2))
        });
        let plain = escape
            .chars()
            .next()
            .filter(|c| matches!(c, '/' | '"' | '\''));
        rest = if let Some((c, len)) = code.or(plain.map(|c| (c, 1))) {
            out.push(c);
            &escape[len..]
        } else {
            out.push_str(&rest[i..rest.len() - escape.len()]);
            escape
        };
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use allmedia_types::{FormatKind, MediaInfo, Protocol};

    use super::*;
    use crate::{DEFAULT_SELECTOR, Selection, Selector};

    fn page_url() -> Url {
        Url::parse("https://site.example/watch/42").expect("url")
    }

    fn media_of(page: &str) -> MediaInfo {
        match from_page(&page_url(), page) {
            Ok(Extraction::Media(m)) => *m,
            other => panic!("expected media, got {other:?}"),
        }
    }

    /// The entries of a page with several videos.
    fn entries_of(page: &str) -> Vec<PlaylistEntry> {
        match from_page(&page_url(), page) {
            Ok(Extraction::Playlist(list)) => {
                assert_eq!(
                    (list.extractor.as_str(), list.id.as_str()),
                    ("generic", "42")
                );
                assert_eq!(list.webpage_url, page_url());
                list.entries
            }
            other => panic!("expected a playlist, got {other:?}"),
        }
    }

    /// Each entry in words: its title and the paths of its formats, or the
    /// link it stands for.
    fn listed(page: &str) -> Vec<String> {
        let words = |entry: &PlaylistEntry| match entry {
            PlaylistEntry::Media(info) => format!("{}: {}", info.title, paths(info)),
            PlaylistEntry::Url { url, .. } => url.to_string(),
        };
        entries_of(page).iter().map(words).collect()
    }

    fn paths(info: &MediaInfo) -> String {
        let paths: Vec<_> = info.formats.iter().map(|f| f.url.path()).collect();
        paths.join(" ")
    }

    fn json_ld(json: &str) -> String {
        format!(r#"<script type="application/ld+json">{json}</script>"#)
    }

    #[test]
    fn open_graph_video() {
        let m = media_of(
            r#"<meta property="og:title" content="Sunset">
               <meta property="og:video" content="https://cdn.example/v/42.mp4">
               <meta property="og:video:secure_url" content="https://cdn.example/v/42.mp4">
               <meta property="og:video:width" content="1280">
               <meta property="og:video:height" content="720">
               <meta property="og:image" content="/thumbs/42.jpg">"#,
        );
        assert_eq!(m.title, "Sunset");
        assert_eq!(m.formats.len(), 1, "duplicates are merged");
        let f = &m.formats[0];
        assert_eq!((f.id.as_str(), f.ext.as_str()), ("og-0", "mp4"));
        assert_eq!((f.width, f.height), (Some(1280), Some(720)));
        assert_eq!(f.kind, FormatKind::Muxed);
        assert_eq!(
            m.thumbnails[0].url.as_str(),
            "https://site.example/thumbs/42.jpg"
        );
    }

    #[test]
    fn json_ld_in_a_graph() {
        let m = media_of(
            r#"<title>Fallback</title>
               <script type="application/ld+json">
               {"@context":"https://schema.org","@graph":[
                 {"@type":"WebPage","name":"page"},
                 {"@type":["VideoObject"],"name":"Talk &amp; demo",
                  "contentUrl":"https://cdn.example/talk.webm",
                  "thumbnailUrl":["https://cdn.example/t1.jpg","https://cdn.example/t2.jpg"],
                  "duration":"PT12M5S"}]}
               </script>"#,
        );
        assert_eq!(m.title, "Talk & demo");
        assert_eq!(m.duration_ms, Some(725_000));
        assert_eq!(m.formats[0].ext, "webm");
        assert_eq!(m.thumbnails.len(), 2);
    }

    #[test]
    fn html5_tags_and_manifests() {
        let m = media_of(
            r#"<title>Radio</title>
               <audio src="/stream/show.mp3"><source src="show.ogg" type="audio/ogg"><source src="blob:x"></audio>
               <script>player.setup({"hls":"https:\/\/cdn.example\/live\/master.m3u8?token=a&amp;b=1"})</script>"#,
        );
        assert_eq!(m.title, "Radio");
        let ids: Vec<_> = m.formats.iter().map(|f| f.id.as_str()).collect();
        assert_eq!(ids, ["manifest-0", "html-1", "html-0"]);
        assert_eq!(m.formats[0].protocol, Protocol::Hls);
        assert_eq!(
            m.formats[0].url.as_str(),
            "https://cdn.example/live/master.m3u8?token=a&b=1"
        );
        assert_eq!(
            m.formats[1].url.as_str(),
            "https://site.example/watch/show.ogg"
        );
        assert_eq!(m.formats[2].kind, FormatKind::AudioOnly);
    }

    #[test]
    fn several_json_ld_objects_are_several_videos() {
        let video = |name: &str, file: &str, seconds: u32| {
            format!(
                r#"{{"@type":"VideoObject","name":"{name}","contentUrl":"/v/{file}.mp4",
                    "description":"About {file}","duration":"PT{seconds}S",
                    "thumbnailUrl":"/t/{file}.jpg"}}"#
            )
        };
        let all = [
            video("First clip", "one", 10),
            video("Second &amp; best", "two", 20),
            video("Third clip", "three", 30),
        ];
        let page = r#"<title>Clips</title><meta property="og:image" content="/page.jpg">
            <meta property="og:description" content="Three clips">"#
            .to_owned()
            + &json_ld(&format!(r#"{{"@graph":[{}]}}"#, all.join(",")));
        let entries = entries_of(&page);
        assert_eq!(entries.len(), 3);
        for (n, (entry, (title, file))) in (1..).zip(entries.iter().zip([
            ("First clip", "one"),
            ("Second & best", "two"),
            ("Third clip", "three"),
        ])) {
            let PlaylistEntry::Media(m) = entry else {
                panic!("{entry:?}");
            };
            let path = format!("/v/{file}.mp4");
            assert_eq!((m.title.as_str(), &m.id), (title, &path));
            assert_eq!(paths(m), path);
            assert_eq!(m.formats[0].id, "ld-0");
            assert_eq!(m.duration_ms, Some(n * 10_000));
            assert_eq!(m.description, Some(format!("About {file}")));
            // The page's own picture is not that of any one of them.
            let pictures: Vec<_> = m.thumbnails.iter().map(|t| t.url.path()).collect();
            assert_eq!(pictures, [format!("/t/{file}.jpg")]);
            let referer = m.http_headers.get("Referer").map(String::as_str);
            assert_eq!(referer, Some("https://site.example/watch/42"));
        }

        // The same three, one object in a script each, one of them twice.
        let scripts = [0, 1, 0, 2].map(|n: usize| json_ld(&all[n])).concat();
        assert_eq!(listed(&scripts).len(), 3);
    }

    #[test]
    fn a_video_keeps_its_id_when_others_come_and_go() {
        /// The ids by title, from a page with these videos. The first is the
        /// page's main one, and every reading has other passes.
        fn read(videos: &[&str], pass: u32, player: impl Fn(&str) -> String) -> Vec<[String; 2]> {
            let link = player(videos[0]);
            let page = format!(
                r#"<meta property="og:title" content="All of them">
                   <meta property="og:video:type" content="video/mp4">
                   <meta property="og:video" content="{link}&token={pass}">"#
            );
            let players = videos.iter().enumerate().map(|(n, name)| {
                let link = player(name);
                format!(
                    r#"<video title="{name}">
                       <source src="{link}&amp;token={pass}" type="video/mp4" label="HD">
                       <source src="{link}&amp;_={n}&amp;small=1" type="video/mp4"></video>"#
                )
            });
            let page = page + &players.collect::<String>();
            let entries = match from_page(&page_url(), &page) {
                Ok(Extraction::Media(only)) => vec![PlaylistEntry::Media(only)],
                Ok(Extraction::Playlist(list)) => list.entries,
                other => panic!("{other:?}"),
            };
            let ids = entries.iter().map(|entry| match entry {
                PlaylistEntry::Media(info) => [info.title.clone(), info.id.clone()],
                other => panic!("{other:?}"),
            });
            ids.collect()
        }

        let in_path = |name: &str| format!("https://cdn.example/{name}/video.mp4?q=1");
        let in_query = |name: &str| format!("/get.php?clip={name}");
        let in_odd_query = |name: &str| format!("/get.php?x={name}");
        for link in [in_path as fn(&str) -> String, in_query, in_odd_query] {
            let before = read(&["a", "b", "c", "d"], 1, link);
            // One is new in front, and one is gone.
            let after = read(&["new", "a", "c", "d"], 2, link);
            for (old, now) in [(0, 1), (2, 2), (3, 3)] {
                assert_eq!(before[old], after[now]);
            }
            assert!(!before.contains(&after[0]), "{after:?}");
            assert!(after.iter().all(|[_, id]| *id != before[1][1]));
            // Also the last one that is left, which has the page's title.
            let left = read(&["c"], 3, link);
            assert_eq!(left, [["All of them".to_owned(), before[2][1].clone()]]);
            for read in [before, after] {
                let ids: HashSet<_> = read.iter().map(|[_, id]| id).collect();
                assert_eq!(ids.len(), 4, "{read:?}");
            }
        }

        // Where only a pass tells them apart, none is taken for another, not
        // even when just one is left.
        let only_pass = |name: &str| format!("/video.mp4?sig={name}");
        let before = read(&["a", "b", "c"], 1, only_pass);
        let ids: HashSet<_> = before.iter().map(|[_, id]| id).collect();
        assert_eq!(ids.len(), 3, "{before:?}");
        assert_eq!(before[0], read(&["new", "a"], 1, only_pass)[1]);
        for others in [&["new", "a"][..], &["new"], &["a"]] {
            let after = read(others, 2, only_pass);
            assert!(!ids.contains(&after[0][1]), "{after:?}");
        }
    }

    /// Numbers that look random and are the same in each run.
    struct Dice(u64);

    impl Dice {
        fn below(&mut self, end: usize) -> usize {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            usize::try_from(self.0 >> 33).expect("31 bits") % end
        }

        fn pick(&mut self, from: &[&str]) -> String {
            from[self.below(from.len())].to_owned()
        }
    }

    /// What names a video in the links of one site. It is little, so that two
    /// videos often differ in one part only.
    struct Site {
        servers: [String; 2],
        params: [String; 2],
        names: [String; 3],
        /// How its links are signed. See [`signed`].
        pass: usize,
    }

    /// The signature that comes with the time at which it was made.
    const SIGNED_AT: usize = 5;

    impl Site {
        fn some(dice: &mut Dice) -> Self {
            let params = "guid v key hash uuid contentId slug code pid entryId streamid stream \
                          channel ep part id file n s hx \
                          e st se t ts time timestamp sid session sessionId start";
            let params: Vec<_> = params.split_whitespace().collect();
            let servers = [
                "",
                "https://anna.site.example",
                "https://nina.site.example",
                "https://cdn#.site.example",
                "https://stream1.site.example",
                "https://stream2.site.example",
                "https://anna.example",
                "https://nina.example",
            ];
            let names = [
                "aaa",
                "nnn",
                "1",
                "2",
                "0a1b2c3d4e5f6a7b8c9d",
                "ffffffffffffffffffff",
                // Like the secret of a visitor, and like times.
                "0b9f6c1e-5a43-4c1d-9d0e-6f2f1c7a8b01",
                "7d1c2a90-31be-4f7e-8a55-c0de12345678",
                "65f1a2b3c4d5e6f708192a3b",
                "65f1a2b3c4d5e6f708192a3c",
                "7000000000000000001",
                "7000000000000000002",
                "1766700000",
                "1766786400",
            ];
            let params = [(); 2].map(|()| dice.pick(&params));
            // The last kind of pass has an `e` of its own.
            let passes = if params.iter().any(|name| name == "e") {
                8
            } else {
                9
            };
            Self {
                servers: [(); 2].map(|()| dice.pick(&servers)),
                params,
                names: [(); 3].map(|()| dice.pick(&names)),
                pass: dice.below(passes),
            }
        }
    }

    /// The link to a video, without its pass.
    fn some_video(site: &Site, dice: &mut Dice) -> String {
        let server = &site.servers[dice.below(2)];
        let param = &site.params[dice.below(2)];
        let name = &site.names[dice.below(3)];
        let path = match dice.below(6) {
            0 => format!("/v/{name}.mp4?q=1"),
            1 => format!("/{name}/master.m3u8?q=1"),
            2 => "/intro.mp4?q=1".to_owned(),
            3 => format!("/get.php?{param}={name}"),
            4 => format!("/proxy.mp4?url=https%3A%2F%2Fcdn.example%2Fplay.mp4%3F{param}%3D{name}"),
            _ => format!("/play.mp4?{param}={name}"),
        };
        format!("{server}{path}")
    }

    /// The same link with the pass of one reading.
    fn signed(video: &str, site: &Site, dice: &mut Dice) -> String {
        let secret = format!("{:020x}", dice.below(1 << 30));
        let time = 1_766_000_000 + dice.below(1_000_000);
        let pass = match site.pass {
            0 => String::new(),
            1 => format!("&token={secret}&expires={time}"),
            2 => format!("&md5={secret}&expires={time}"),
            3 => format!("&Expires={time}&Signature={secret}&Key-Pair-Id=K1"),
            4 => format!("&X-Amz-Date=20261226T1{time}Z&X-Amz-Signature={secret}"),
            SIGNED_AT => format!("&ts={time}&sign={secret}"),
            6 => format!("&hdnts=exp={time}~hmac={secret}"),
            7 => {
                let hour = dice.below(24);
                format!("&sv=2024-11-04&st=2026-12-26T{hour}:00:00Z&se=2026-12-28&sig={secret}")
            }
            _ => format!("&st=Ab{secret}&e={time}"),
        };
        let server = dice.below(9).to_string();
        video.replace('#', &server) + &pass
    }

    #[test]
    fn no_page_gives_a_job_another_video() {
        /// The id and the video of every entry of a page with these.
        fn read(videos: &[String], site: &Site, dice: &mut Dice) -> Vec<(String, String)> {
            let links: Vec<_> = videos
                .iter()
                .map(|video| signed(video, site, dice))
                .collect();
            let players = links.iter().map(|link| {
                let link = link.replace('&', "&amp;");
                format!(r#"<video><source src="{link}" type="video/mp4"></video>"#)
            });
            let entries = match from_page(&page_url(), &players.collect::<String>()) {
                Ok(Extraction::Media(only)) => vec![PlaylistEntry::Media(only)],
                Ok(Extraction::Playlist(list)) => list.entries,
                other => panic!("{other:?}"),
            };
            assert_eq!(entries.len(), videos.len(), "{links:?}");
            let ids = entries.into_iter().map(|entry| match entry {
                PlaylistEntry::Media(info) => {
                    let link = |link: &&String| {
                        page_url().join(link).ok().as_ref() == Some(&info.formats[0].url)
                    };
                    let at = links.iter().position(|l| link(&l)).expect("one of them");
                    (info.id, videos[at].clone())
                }
                other => panic!("{other:?}"),
            });
            ids.collect()
        }

        let dice = &mut Dice(0x5eed);
        let (mut stayed, mut lost, mut left) = (0, 0, 0);
        for _ in 0..1500 {
            let site = Site::some(dice);
            let mut videos: Vec<String> = Vec::new();
            while videos.len() < 6 {
                let video = some_video(&site, dice);
                if !videos.contains(&video) {
                    videos.push(video);
                }
            }
            // The page has the first four, and later the last four.
            let before = read(&videos[..4], &site, dice);
            let turned = dice.below(4);
            videos[2..].rotate_left(turned);
            let after = read(&videos[2..], &site, dice);
            for (id, video) in &before {
                let found = after.iter().filter(|(now, _)| now == id);
                let found: Vec<_> = found.map(|(_, video)| video).collect();
                let is_there = after.iter().any(|(_, now)| now == video);
                match found.as_slice() {
                    [now] if *now == video => stayed += 1,
                    [] if !is_there => left += 1,
                    // It may be when something was recorded.
                    [] if site.pass == SIGNED_AT => lost += 1,
                    _ => panic!("{video} has the id {id}, and so has {found:?}"),
                }
            }
        }
        assert_eq!((stayed + lost, left), (3000, 3000));
        assert!(lost < 500, "{lost}");
    }

    #[test]
    fn one_video_described_in_three_ways() {
        let og = r#"<meta property="og:title" content="Sunset">
            <meta property="og:video" content="https://cdn.example/og.mp4">
            <meta name="twitter:player:stream" content="https://cdn.example/tw.mp4">"#;
        let ld = json_ld(
            r#"{"@type":"VideoObject","name":"Sunset over the bay","duration":"PT9S",
                "contentUrl":"https://cdn.example/ld.mp4","embedUrl":"https://site.example/embed/42"}"#,
        );
        let player = r#"<video title="Player" poster="/p.jpg" src="/a.mp4">
            <source src="/b.webm" type="video/webm"><source src="/c.m3u8"></video>"#;
        let script = r#"<script>hls = "https://cdn.example/d.m3u8"</script>"#;
        for (page, title, files) in [
            (
                [og, &ld, player, script].concat(),
                "Sunset",
                "/og.mp4 /tw.mp4 /ld.mp4 /c.m3u8 /b.webm /a.mp4 /d.m3u8",
            ),
            ([og, &ld].concat(), "Sunset", "/og.mp4 /tw.mp4 /ld.mp4"),
            (
                [og, player].concat(),
                "Sunset",
                "/og.mp4 /tw.mp4 /c.m3u8 /b.webm /a.mp4",
            ),
            (
                [player, &ld].concat(),
                "Sunset over the bay",
                "/ld.mp4 /c.m3u8 /b.webm /a.mp4",
            ),
            (player.to_owned(), "42", "/c.m3u8 /b.webm /a.mp4"),
        ] {
            let m = media_of(&page);
            assert_eq!((m.title.as_str(), paths(&m).as_str()), (title, files));
            let own = if page.contains("<video") {
                "/a.mp4"
            } else {
                "cdn.example/ld.mp4"
            };
            assert_eq!(m.id, own);
        }
        let m = media_of(&[og, &ld, player, script].concat());
        let ids: Vec<_> = m.formats.iter().map(|f| f.id.as_str()).collect();
        assert_eq!(
            ids,
            [
                "og-0",
                "twitter-0",
                "ld-0",
                "html-2",
                "html-1",
                "html-0",
                "manifest-0"
            ]
        );
        assert_eq!(m.duration_ms, Some(9_000));
        assert_eq!(m.thumbnails[0].url.path(), "/p.jpg");
    }

    #[test]
    fn several_players_are_several_videos() {
        let page = r#"<title>Garden</title>
            <video src="/a.mp4" title=" Rose
                bed "></video>
            <video aria-label="Pond"><source src="/b.mp4"><source src="/b.webm"></video>
            <audio src="/c.mp3" title=""></audio>"#;
        let want = [
            "Rose bed: /a.mp4",
            "Pond: /b.webm /b.mp4",
            "Garden (3): /c.mp3",
        ];
        assert_eq!(listed(page), want);

        // A name that all of them have is none.
        let page = r#"<title>Garden</title>
            <video src="/a.mp4" aria-label="Video player"></video>
            <video src="/b.mp4" aria-label="Video player"></video>"#;
        assert_eq!(listed(page), ["Garden (1): /a.mp4", "Garden (2): /b.mp4"]);

        // The copy for small screens is no other video.
        let player = r#"<video src="/a.mp4"></video>"#;
        assert_eq!(media_of(&player.repeat(2)).title, "42");
        let copies = r#"<video><source src="/a.webm"><source src="/a.mp4"></video>"#;
        let m = media_of(&[player, copies, player].concat());
        assert_eq!(paths(&m), "/a.webm /a.mp4");
    }

    #[test]
    fn places_that_share_a_link_describe_one_video() {
        let og = r#"<meta property="og:title" content="Best of">
            <meta property="og:description" content="Page text">
            <meta property="og:video" content="/two.mp4">"#;
        let ld = json_ld(
            r#"[{"@type":"VideoObject","name":"One","contentUrl":"/one.mp4"},
                {"@type":"VideoObject","name":"Two","contentUrl":"/two.mp4"}]"#,
        );
        let player = r#"<video src="/one.webm" title="Uno"><source src="/one.mp4"></video>"#;
        // The main video is the second object's, the player the first's.
        let page = [og, &ld, player].concat();
        assert_eq!(listed(&page), ["Two: /two.mp4", "One: /one.mp4 /one.webm"]);
        let entries = entries_of(&page);
        let PlaylistEntry::Media(two) = &entries[0] else {
            panic!("{entries:?}");
        };
        assert_eq!(two.description.as_deref(), Some("Page text"));

        // Through a link they both have, two others are one.
        let page = r#"<video src="/a.mp4"></video><video src="/b.mp4"></video>
            <video src="/x.mp4"></video><video src="/b.mp4"><source src="/a.mp4"></video>"#;
        assert_eq!(listed(page), ["42 (1): /b.mp4 /a.mp4", "42 (2): /x.mp4"]);

        // Where to start and how to connect make no other file.
        let page = r#"<video src="/a.mp4#t=0.1"></video><video src="/x.mp4"></video>
            <video src="http://site.example/a.mp4"></video><video src="/a.mp4?v=2"></video>"#;
        let want = ["42 (1): /a.mp4 /a.mp4", "42 (2): /x.mp4", "42 (3): /a.mp4"];
        assert_eq!(listed(page), want);
        let twice = r#"<video src="/a.mp4#t=0.1"></video><video src="/a.mp4"></video>"#;
        let m = media_of(twice);
        assert_eq!(m.formats.len(), 1);
        assert_eq!(m.formats[0].url.as_str(), "https://site.example/a.mp4");
    }

    #[test]
    fn one_object_or_player_among_several_of_the_other_kind() {
        let og = r#"<meta property="og:title" content="Main"><meta property="og:video" content="/og.mp4">"#;
        let ld = |name: &str| {
            json_ld(&format!(
                r#"{{"@type":"VideoObject","name":"{name}","contentUrl":"/{name}.mp4"}}"#
            ))
        };
        let player = |name: &str| format!(r#"<video src="/{name}.webm"></video>"#);
        // Whose player it is nobody says, but the main video has it.
        let page = [og, &ld("a"), &ld("b"), &player("c")].concat();
        assert_eq!(
            listed(&page),
            ["Main: /og.mp4 /c.webm", "a: /a.mp4", "b: /b.mp4"]
        );
        let page = [ld("a"), ld("b"), player("c")].concat();
        assert_eq!(listed(&page), ["a: /a.mp4", "b: /b.mp4", "42 (3): /c.webm"]);
        // The other way round.
        let page = [og, &ld("a"), &player("b"), &player("c")].concat();
        assert_eq!(
            listed(&page),
            [
                "a: /og.mp4 /a.mp4",
                "Main (2): /b.webm",
                "Main (3): /c.webm"
            ]
        );
        // The main video has one player and the object the other.
        let players = r#"<video src="/og.mp4"></video><video src="/a.mp4"></video>"#;
        let page = [og, &ld("a"), players].concat();
        assert_eq!(listed(&page), ["Main: /og.mp4", "a: /a.mp4"]);
    }

    #[test]
    fn a_player_without_a_link_is_one_more_video() {
        // Beside a player that a script fills, another one shows something
        // else than the main video: an ad, or a preview.
        let og = r#"<meta property="og:title" content="Main">
            <meta property="og:description" content="Page text">
            <meta property="og:video" content="/main.mp4">"#;
        let ld = json_ld(r#"{"@type":"VideoObject","name":"Talk","contentUrl":"/talk.mp4"}"#);
        let promo = r#"<video src="/promo.mp4" autoplay muted loop></video>"#;
        for empty in [
            r#"<video id="player"></video>"#,
            r#"<video src="blob:https://site.example/1-2"></video>"#,
            r#"<video><source src="" type="video/mp4"></video>"#,
            "<audio></audio>",
        ] {
            for players in [[empty, promo], [promo, empty]] {
                let players = players.concat();
                assert_eq!(
                    listed(&format!("{og}{players}")),
                    ["Main: /main.mp4", "Main (2): /promo.mp4"]
                );
                assert_eq!(
                    listed(&format!("{ld}{players}")),
                    ["Talk: /talk.mp4", "42 (2): /promo.mp4"]
                );
                assert_eq!(
                    listed(&format!("{og}{ld}{players}")),
                    ["Talk: /main.mp4 /talk.mp4", "Main (2): /promo.mp4"]
                );
            }
            // On its own it shows what the page describes.
            let m = media_of(&format!("{og}{ld}{empty}"));
            assert_eq!(m.title, "Main");
            assert_eq!(paths(&m), "/main.mp4 /talk.mp4");
        }

        // The only one to be found has its own name, or that of the page.
        let title = r#"<meta property="og:title" content="Main">
            <meta property="og:description" content="Page text">"#;
        let page = format!("{title}<video></video>{promo}");
        let m = media_of(&page);
        assert_eq!(m.title, "Main");
        assert_eq!(m.description.as_deref(), Some("Page text"));
        let m = media_of(&page.replace("loop", r#"title="Promo""#));
        assert_eq!(m.title, "Promo");
    }

    #[test]
    fn pictures_that_are_no_links() {
        let placeholder = "data:image/gif;base64,R0lGODlhAQABAAAAACw=";
        let pictures = |page: &str| -> Vec<String> {
            let thumbnails = media_of(page).thumbnails;
            thumbnails.iter().map(|t| t.url.to_string()).collect()
        };
        let player = |poster: &str| format!(r#"<video src="/a.mp4" poster="{poster}"></video>"#);
        let real = player(" /p.jpg ");
        assert_eq!(pictures(&real), ["https://site.example/p.jpg"]);
        for link in [placeholder, "javascript:void(0)", "blob:x", "", " "] {
            let player = player(link);
            assert!(pictures(&player).is_empty(), "{link}");
            // Another copy of the player has the picture.
            assert_eq!(pictures(&(player.clone() + &real)).len(), 1, "{link}");
            let page = format!(
                r#"<meta property="og:image" content="{link}">{player}{}"#,
                json_ld(&format!(
                    r#"{{"@type":"VideoObject","thumbnailUrl":["{link}","/t.jpg"]}}"#
                ))
            );
            assert_eq!(pictures(&page), ["https://site.example/t.jpg"], "{link}");
        }
    }

    #[test]
    fn a_player_that_loads_late_is_one_player() {
        let page = r#"<meta property="og:video" content="/main.mp4">
            <video class="lazy" data-src="/main.webm"></video>
            <noscript><video src="/main.webm"></video></noscript>"#;
        assert_eq!(paths(&media_of(page)), "/main.mp4 /main.webm");
    }

    #[test]
    fn an_object_without_a_link_is_one_more_video() {
        let og = r#"<meta property="og:title" content="Main &amp; more">
            <meta property="og:description" content="Page text">
            <meta property="og:video" content="/main.mp4">"#;
        let main = r#"{"@type":"VideoObject","name":"Main &amp; more","duration":"PT60S"}"#;
        let related = r#"{"@type":"VideoObject","name":"Related","duration":"PT5S",
            "description":"Another","contentUrl":"/related.mp4"}"#;
        let media = |page: &str| -> Vec<MediaInfo> {
            let info = |entry| match entry {
                PlaylistEntry::Media(info) => *info,
                other => panic!("{other:?}"),
            };
            entries_of(page).into_iter().map(info).collect()
        };
        let say = |m: &MediaInfo| {
            let text = m.description.clone().unwrap_or_default();
            format!("{}: {} {:?} {text}", m.title, paths(m), m.duration_ms)
        };
        // The main video keeps what is said of it, and the other its own.
        for list in [[main, related], [related, main]] {
            let page = og.to_owned() + &json_ld(&format!("[{}]", list.join(",")));
            let got: Vec<_> = media(&page).iter().map(say).collect();
            let want = [
                "Main & more: /main.mp4 Some(60000) Page text",
                "Related: /related.mp4 Some(5000) Another",
            ];
            assert_eq!(got, want);
        }
        // Whose player it is nobody says.
        let both = json_ld(&format!("[{main},{related}]"));
        let page = format!(r#"<title>T</title><video src="/main.mp4"></video>{both}"#);
        let got: Vec<_> = media(&page).iter().map(say).collect();
        let want = [
            "Related: /related.mp4 Some(5000) Another",
            "T (2): /main.mp4 None ",
        ];
        assert_eq!(got, want);
        // The only one with a link is not the one that the page is about.
        let page = og.replace("og:video", "og:other") + &both;
        assert_eq!(
            say(&media_of(&page)),
            "Related: /related.mp4 Some(5000) Another"
        );

        // On its own it describes what there is, wherever that was found.
        let script = r#"<script>x = "https://site.example/v.m3u8"</script>"#;
        for found in [r#"<video src="/v.m3u8"></video>"#, script] {
            let page = found.to_owned() + &json_ld(main);
            assert_eq!(say(&media_of(&page)), "Main & more: /v.m3u8 Some(60000) ");
        }
        // What stands inside of one is part of it.
        let song = r#"{"@type":"VideoObject","name":"Song","contentUrl":"/song.mp4",
            "audio":[{"@type":"AudioObject","name":"Sound"}]}"#;
        let m = media_of(&(og.to_owned() + &json_ld(song)));
        assert_eq!(paths(&m), "/main.mp4 /song.mp4");
        // Several leave open which of them it is.
        let others = json_ld(&format!(
            "[{main},{}]",
            related.replace("contentUrl", "url")
        ));
        assert_eq!(
            say(&media_of(&(script.to_owned() + &others))),
            "42: /v.m3u8 None "
        );
        // Unless the page has only one of them itself.
        let m = media_of(&[og, &others, script].concat());
        assert_eq!(
            say(&m),
            "Main & more: /main.mp4 /v.m3u8 Some(60000) Page text"
        );
    }

    #[test]
    fn an_object_with_the_title_of_the_page_is_its_main_video() {
        let og = r#"<meta property="og:title" content="Main">
            <meta property="og:video" content="/main.mp4">"#;
        let object = |name: &str, more: &str| {
            json_ld(&format!(
                r#"{{"@type":"VideoObject","name":"{name}","duration":"PT60S"{more}}}"#
            ))
        };
        let link = |file: &str| format!(r#","contentUrl":"/{file}.mp4""#);
        let main = object("Main", &link("main-hd"));
        let related = object("Related", "");
        let player = r#"<video src="/main-sd.mp4"></video>"#;
        for (page, files) in [
            ([og, &main, &related].concat(), "/main.mp4 /main-hd.mp4"),
            ([og, &related, &main].concat(), "/main.mp4 /main-hd.mp4"),
            (
                [og, &main, &related, player].concat(),
                "/main.mp4 /main-hd.mp4 /main-sd.mp4",
            ),
            // One that says where it is, under another name, and one that has
            // the title.
            (
                [
                    og,
                    &object("Main | Site", &link("main")),
                    &object("Main", ""),
                ]
                .concat(),
                "/main.mp4",
            ),
            // A page about one that it has no link to, but a player.
            (
                [
                    &og.replace("og:video", "og:other"),
                    &object("Main", ""),
                    &related,
                    player,
                ]
                .concat(),
                "/main-sd.mp4",
            ),
        ] {
            let m = media_of(&page);
            assert_eq!(paths(&m), files);
            assert_eq!(m.title.split(" |").next(), Some("Main"));
            assert_eq!(m.duration_ms, Some(60_000));
        }

        // What the page says of itself it says of that video.
        let page = [
            r#"<meta property="og:title" content="Main">
               <meta property="og:image" content="/main.jpg">
               <meta property="og:description" content="Text">"#,
            &object("Main", ""),
            &related,
            player,
        ]
        .concat();
        let says = |m: &MediaInfo| {
            let pictures: Vec<_> = m.thumbnails.iter().map(|t| t.url.path()).collect();
            (
                pictures.join(" "),
                m.description.clone().unwrap_or_default(),
            )
        };
        let own = ("/main.jpg".to_owned(), "Text".to_owned());
        let m = media_of(&page);
        assert_eq!((m.title.as_str(), m.duration_ms), ("Main", Some(60_000)));
        assert_eq!(paths(&m), "/main-sd.mp4");
        assert_eq!(says(&m), own);
        // Also among others with a link, unless two have that title.
        let nothing = || (String::new(), String::new());
        for (first, second, want) in [
            ("Main", "Other", [own.clone(), nothing()]),
            ("Other", "Main", [nothing(), own.clone()]),
            ("Main", "Main", [nothing(), nothing()]),
        ] {
            let objects = object(first, &link("a")) + &object(second, &link("b"));
            let got = entries_of(&(page.replace(player, "") + &objects));
            let got: Vec<_> = got
                .iter()
                .map(|entry| match entry {
                    PlaylistEntry::Media(m) => says(m),
                    other => panic!("{other:?}"),
                })
                .collect();
            assert_eq!(got, want, "{first}, {second}");
        }

        // The others with a link stay videos of their own.
        let other = object("Other", &link("other"));
        assert_eq!(
            listed(&[og, &main, &other].concat()),
            ["Main: /main.mp4 /main-hd.mp4", "Other: /other.mp4"]
        );
        // Two of that title: nobody says which.
        let page = [og, &main, &object("Main", &link("b"))].concat();
        assert_eq!(entries_of(&page).len(), 3);
        // A link says more than a title, and so does a player for each.
        let page = [og, &main, &object("Two", &link("main"))].concat();
        assert_eq!(listed(&page), ["Two: /main.mp4", "Main: /main-hd.mp4"]);
        let players = r#"<video src="/main.mp4"></video><video src="/main-hd.mp4"></video>"#;
        assert_eq!(entries_of(&[og, &main, players].concat()).len(), 2);
    }

    #[test]
    fn a_titled_object_with_a_link_does_not_take_the_player() {
        let title = r#"<meta property="og:title" content="Main">"#;
        let object = |name: &str, more: &str| {
            json_ld(&format!(
                r#"{{"@type":"VideoObject","name":"{name}"{more}}}"#
            ))
        };
        let promo = r#"<video src="/promo.mp4" autoplay muted loop></video>"#;
        let embed = r#","embedUrl":"https://p.example/e/1""#;
        let related = object("Rel", "");
        for (own, first) in [
            (embed, "https://p.example/e/1"),
            (r#","contentUrl":"/main.mp4""#, "Main: /main.mp4"),
        ] {
            let page = [title, &object("Main", own), &related, promo].concat();
            assert_eq!(listed(&page), [first, "Main (2): /promo.mp4"]);
        }
        // The only object is about the only player.
        let m = media_of(&[title, &object("Main", embed), promo].concat());
        assert_eq!(
            (m.title.as_str(), paths(&m).as_str()),
            ("Main", "/promo.mp4")
        );
    }

    #[test]
    fn a_stream_in_a_script_is_that_of_the_only_video_there() {
        let og = r#"<meta property="og:title" content="Main">
            <meta property="og:video" content="/main.mp4">"#;
        let object = |name: &str, more: &str| {
            json_ld(&format!(
                r#"{{"@type":"VideoObject","name":"{name}"{more}}}"#
            ))
        };
        let link = |file: &str| format!(r#","contentUrl":"/{file}.mp4""#);
        let related = object("Related", "");
        let empty = "<video></video>";
        let script = |links: &[&str]| -> String {
            let line = |link: &&str| format!("<script>x = 'https://site.example{link}'</script>");
            links.iter().map(line).collect()
        };
        let both = object("Main", &link("main")) + &related;
        let described = object("Main", "") + &related;
        let title = "<title>Main</title>";
        let hls_and_dash = script(&["/hls/master.m3u8", "/dash/v.mpd"]);
        for (page, files) in [
            (
                [og, &both, &script(&["/hls/master.m3u8"])].concat(),
                "/main.mp4 /hls/master.m3u8",
            ),
            (
                [og, &both, &hls_and_dash].concat(),
                "/main.mp4 /dash/v.mpd /hls/master.m3u8",
            ),
            (
                [title, &described, empty, &hls_and_dash].concat(),
                "/dash/v.mpd /hls/master.m3u8",
            ),
            (
                [title, &described, &hls_and_dash].concat(),
                "/dash/v.mpd /hls/master.m3u8",
            ),
        ] {
            let m = media_of(&page);
            assert_eq!((m.title.as_str(), paths(&m).as_str()), ("Main", files));
        }
        // Two of a kind may be of two, and so may one beside two players or
        // two links.
        let one = script(&["/a.m3u8"]);
        let two = script(&["/a.m3u8", "/b.m3u8"]);
        for (page, count) in [
            ([og, &both, &two].concat(), 3),
            (og.replace(".mp4", ".m3u8") + &described + &one, 2),
            ([title, &described, empty, &two].concat(), 2),
            ([og, &both, &object("Other", &link("b")), &one].concat(), 3),
            ([og, &both, empty, empty, &one].concat(), 2),
        ] {
            assert_eq!(entries_of(&page).len(), count, "{page}");
        }
    }

    #[test]
    fn objects_that_are_there_more_than_once() {
        let of = |id: &str, rest: &str| {
            json_ld(&format!(
                r#"{{"@type":"VideoObject","@id":"{id}","duration":"PT9S",{rest}}}"#
            ))
        };
        let file = r#""name":"Main","contentUrl":"/a.mp4""#;
        let embed = r#""name":"Main","embedUrl":"https://site.example/embed/42""#;
        // One id is one object, also when it is relative to the page.
        for id in ["#v", "https://site.example/watch/42#v", " #v"] {
            let page = of("#v", file) + &of(id, embed);
            let m = media_of(&page);
            assert_eq!((m.title.as_str(), paths(&m).as_str()), ("Main", "/a.mp4"));
            assert_eq!(m.duration_ms, Some(9_000));
            let page = of(id, embed) + &of("#v", file);
            assert_eq!(paths(&media_of(&page)), "/a.mp4");
        }
        // What only one of them says is said of the video.
        let page = of("#v", r#""contentUrl":"/a.mp4""#) + &of("#v", r#""name":"Main""#);
        assert_eq!(media_of(&page).title, "Main");
        // No id, or one that means nothing outside of its script.
        for id in ["", "_:b0"] {
            let page = of(id, file) + &of(id, r#""name":"Main","contentUrl":"/b.mp4""#);
            assert_eq!(listed(&page), ["42 (1): /a.mp4", "42 (2): /b.mp4"]);
        }
        // An id that a site gives to all its videos.
        let page = of("#v", file) + &of("#v", r#""name":"Other","contentUrl":"/b.mp4""#);
        assert_eq!(listed(&page), ["Main: /a.mp4", "Other: /b.mp4"]);

        // The same words twice are one description, with a link or without.
        let og = r#"<meta property="og:title" content="T">
            <meta property="og:video" content="/og.mp4">"#;
        let twice = json_ld(r#"{"@type":"VideoObject","name":"Main","duration":"PT9S"}"#).repeat(2);
        let m = media_of(&[og, &twice].concat());
        assert_eq!(
            (paths(&m).as_str(), m.duration_ms),
            ("/og.mp4", Some(9_000))
        );

        // Nor is one without a link another video than its namesake, or one
        // that is only mentioned.
        let mention = r##"{"@type":"WebPage","video":{"@type":"VideoObject","@id":"#other"}}"##;
        let linked = json_ld(&format!(r#"{{"@type":"VideoObject",{file}}}"#));
        let m = media_of(&[og, &json_ld(mention), &twice, &linked].concat());
        assert_eq!(
            (m.title.as_str(), paths(&m).as_str()),
            ("T", "/og.mp4 /a.mp4")
        );
        assert_eq!(m.duration_ms, Some(9_000));
    }

    #[test]
    fn encodings_of_one_object() {
        let page = json_ld(
            r#"{"@type":"NewsArticle","name":"News","associatedMedia":[
                {"@type":"VideoObject","name":"Flood","contentUrl":"/flood.mp4","encoding":[
                    {"@type":"MediaObject","contentUrl":"/flood.webm"},
                    {"@type":"MediaObject","contentUrl":"/play?f=3","encodingFormat":"video/mp4"},
                    {"@type":"ImageObject","contentUrl":"/flood.jpg"}]},
                {"@type":"VideoObject","name":"Rescue","contentUrl":["/r.mp4","/r.webm"]}]}"#,
        );
        assert_eq!(
            listed(&page),
            [
                "Flood: /play /flood.webm /flood.mp4",
                "Rescue: /r.webm /r.mp4"
            ]
        );
    }

    #[test]
    fn the_sound_of_a_video_is_part_of_it() {
        let og = r#"<meta property="og:title" content="Main">
            <meta property="og:video" content="/main.mp4">"#;
        let player = r#"<video src="/main-sd.mp4"></video>"#;
        let video = |audio: &str| {
            json_ld(&format!(
                r#"{{"@type":"VideoObject","name":"Talk","duration":"PT9S",
                    "contentUrl":"/main-hd.mp4","audio":{audio}}}"#
            ))
        };
        let file = r#"{"@type":"AudioObject","name":"Sound","contentUrl":"/main.m4a"}"#;
        let encoded = r#"[{"@type":"AudioObject","encoding":
            {"@type":"AudioObject","contentUrl":"/main.m4a"}}]"#;
        for audio in [file, encoded] {
            let m = media_of(&[og, &video(audio), player].concat());
            assert_eq!(m.title, "Main");
            assert_eq!(paths(&m), "/main.mp4 /main-hd.mp4 /main-sd.mp4 /main.m4a");
            assert_eq!(m.formats[3].kind, FormatKind::AudioOnly);
            assert_eq!(m.duration_ms, Some(9_000));
        }
        // On its own it is what there is.
        assert_eq!(paths(&media_of(&json_ld(file))), "/main.m4a");
    }

    #[test]
    fn manifests_in_scripts_beside_several_videos() {
        let players =
            r#"<title>T</title><video src="/v/a.mp4"></video><video src="/v/b.mp4"></video>"#;
        let script = |links: &[&str]| -> String {
            let links = links.iter();
            links
                .map(|link| format!(r#"<script>x = "https://site.example{link}"</script>"#))
                .collect()
        };
        // Never the first one's by default.
        let page = players.to_owned() + &script(&["/live/index.m3u8"]);
        let want = [
            "T (1): /v/a.mp4",
            "T (2): /v/b.mp4",
            "T (3): /live/index.m3u8",
        ];
        assert_eq!(listed(&page), want);
        // The address tells whose it is, or that two are one.
        let page = players.to_owned()
            + &script(&[
                "/v/b.m3u8",
                "/v/c.m3u8",
                "/v/c.mpd",
                "/v/c.mpd?id=2",
                "/v/b.mpd",
            ]);
        let want = [
            "T (1): /v/a.mp4",
            "T (2): /v/b.mp4 /v/b.mpd /v/b.m3u8",
            "T (3): /v/c.mpd /v/c.m3u8",
            "T (4): /v/c.mpd",
        ];
        assert_eq!(listed(&page), want);

        // Two players that a script fills are two videos as well; one is not.
        let streams = script(&["/one.m3u8", "/two.m3u8"]);
        let empty = r#"<video id="p"></video>"#;
        assert_eq!(listed(&(empty.repeat(2) + &streams)).len(), 2);
        for page in [empty.to_owned() + &streams, streams.clone()] {
            assert_eq!(paths(&media_of(&page)), "/two.m3u8 /one.m3u8");
        }
        // One stream is one video, however many players there are.
        let page = empty.repeat(2) + &script(&["/one.m3u8"]);
        assert_eq!(media_of(&page).title, "42");
    }

    #[test]
    fn pictures_are_no_players() {
        let picture = r#"<picture><source srcset="/a.webp" type="image/webp">
            <source srcset="/a.avif"><img src="/a.jpg"></picture>"#;
        let pictures = picture.repeat(3);
        let script = r#"<script>x = ["https://site.example/v/master.m3u8",
            "https://site.example/dash/v.mpd"]</script>"#;
        let og = r#"<meta property="og:video" content="/main.mp4">"#;
        let m = media_of(&[og, &pictures, script].concat());
        assert_eq!(paths(&m), "/main.mp4 /dash/v.mpd /v/master.m3u8");
        // The same with a player that the script fills, or that has a file.
        let m = media_of(&[&pictures, r#"<video id="p"></video>"#, script].concat());
        assert_eq!(paths(&m), "/dash/v.mpd /v/master.m3u8");
        let m = media_of(&[&pictures, r#"<video src="/a.mp4"></video>"#, script].concat());
        assert_eq!(paths(&m), "/a.mp4 /dash/v.mpd /v/master.m3u8");
        // A `<source>` that has yet to get its link is no player either.
        let lazy = r#"<my-player><source src="" data-src="/a.mp4"></my-player>"#;
        let m = media_of(&[og, &lazy.repeat(2), script].concat());
        assert_eq!(paths(&m), "/main.mp4 /dash/v.mpd /v/master.m3u8");
    }

    #[test]
    fn videos_that_other_pages_show() {
        let ld = |name: &str, links: &str| {
            json_ld(&format!(
                r#"{{"@type":"VideoObject","name":"{name}",{links}}}"#
            ))
        };
        let og = r#"<meta property="og:title" content="Main">
            <meta property="og:video" content="https://p.example/e/1">
            <meta property="og:video:type" content="text/html">"#;
        // Each is a link for whoever knows that site.
        let page = [
            og,
            &ld("One", r#""embedUrl":"https://p.example/e/1""#),
            &ld("Two", r#""embedUrl":"https://p.example/e/2""#),
            &ld(
                "Three",
                r#""embedUrl":"https://p.example/e/3","contentUrl":"/3.mp4""#,
            ),
            &ld("Four", r#""embedUrl":"https://site.example/watch/42#four""#),
        ]
        .concat();
        let want = [
            "https://p.example/e/1",
            "https://p.example/e/2",
            "Three: /3.mp4",
        ];
        assert_eq!(listed(&page), want);

        // One player page for all of them does not make them one.
        let page = [
            og,
            &ld(
                "One",
                r#""embedUrl":"https://p.example/e/1","contentUrl":"/1.mp4""#,
            ),
            &ld(
                "Two",
                r#""embedUrl":"https://p.example/e/1","contentUrl":"/2.mp4""#,
            ),
        ]
        .concat();
        assert_eq!(listed(&page), ["One: /1.mp4", "Two: /2.mp4"]);

        // A page that shows itself has nothing to offer.
        let page = ld("Self", r##""embedUrl":"#player","contentUrl":"/watch/42""##);
        let got = from_page(&page_url(), &page);
        assert!(matches!(got, Err(ExtractError::NoMedia(_))), "{got:?}");
    }

    #[test]
    fn a_page_that_is_called_like_a_file() {
        let page = Url::parse("https://site.example/wiki/File:A.webm").expect("url");
        let ld = |links: &str| json_ld(&format!(r#"{{"@type":"VideoObject",{links}}}"#));
        let file = r#""contentUrl":"/files/A.webm""#;
        let embed = r#""embedUrl":"https://site.example/wiki/File:A.webm?embed=1""#;
        for (markup, want) in [
            // Its player for other sites is a page as well.
            (ld(&format!("{file},{embed}")), "/files/A.webm"),
            // A file that is there under another query is a file.
            (
                r#"<video src="?raw=1"></video>"#.to_owned(),
                "/wiki/File:A.webm",
            ),
            // And one elsewhere, whatever it is called.
            (ld(r#""embedUrl":"/files/A.webm""#), "/files/A.webm"),
        ] {
            match from_page(&page, &markup) {
                Ok(Extraction::Media(m)) => assert_eq!(paths(&m), want, "{markup}"),
                other => panic!("{markup}: {other:?}"),
            }
        }
    }

    #[test]
    fn links_that_are_no_videos() {
        // An object for a document is no video beside one, nor is the Flash
        // player that old pages name.
        let video = r#"<video src="/a.mp4"></video>"#;
        let pdf = json_ld(r#"{"@type":"MediaObject","contentUrl":"/handout.pdf"}"#);
        let flash = r#"<meta property="og:video" content="/player.swf">"#;
        for other in [&pdf.repeat(2), flash] {
            assert_eq!(paths(&media_of(&format!("{other}{video}"))), "/a.mp4");
        }
        // Alone it is what the page has.
        let got = from_page(&page_url(), &pdf);
        assert!(matches!(&got, Ok(Extraction::Redirect(url)) if url.path() == "/handout.pdf"));

        // Nor does it take the place of the only object, whether it stands
        // beside that or inside.
        let og = r#"<meta property="og:title" content="Main">
            <meta property="og:video" content="/main.mp4">"#;
        let ld = |more: &str| {
            json_ld(&format!(
                r#"{{"@type":"VideoObject","name":"Talk","duration":"PT9S",
                    "contentUrl":"/main-hd.mp4"{more}}}"#
            ))
        };
        let player = r#"<video src="/main-sd.mp4"></video>"#;
        let caption = |more: &str| ld(&format!(r#","caption":{{"@type":"MediaObject"{more}}}"#));
        for page in [
            [og, &pdf, &ld(""), player].concat(),
            [og, &ld(""), player, &pdf.repeat(2)].concat(),
            [og, &caption(r#","contentUrl":"/en.vtt""#), player].concat(),
            [
                og,
                &caption(r#","contentUrl":"/subs?id=3","encodingFormat":"text/vtt""#),
                player,
            ]
            .concat(),
            [og, &caption(r#","text":"Hello""#), player].concat(),
            [
                &flash.replace("og:video", "og:video:url"),
                og,
                &ld(""),
                player,
            ]
            .concat(),
        ] {
            let m = media_of(&page);
            let files = "/main.mp4 /main-hd.mp4 /main-sd.mp4";
            assert_eq!((m.title.as_str(), paths(&m).as_str()), ("Main", files));
            assert_eq!(m.duration_ms, Some(9_000));
        }

        // What is said of a video whose own link is of no use still holds.
        let old = json_ld(
            r#"{"@type":"VideoObject","name":"Talk","duration":"PT9S","contentUrl":"/talk.swf"}"#,
        );
        let script = r#"<script>x = "https://site.example/v.m3u8"</script>"#;
        for (found, path) in [(video, "/a.mp4"), (script, "/v.m3u8")] {
            let m = media_of(&[&pdf, &old, found].concat());
            assert_eq!((m.title.as_str(), paths(&m).as_str()), ("Talk", path));
            assert_eq!(m.duration_ms, Some(9_000));
        }
        // Sources that a script has yet to fill in.
        let page = r##"<video src=""><source src="#" type="video/mp4"></video>"##;
        let got = from_page(&page_url(), page);
        assert!(matches!(got, Err(ExtractError::NoMedia(_))), "{got:?}");
    }

    #[test]
    fn a_page_has_limits() {
        let players: String = (0..3000)
            .map(|n| format!(r#"<video src="/{n}.mp4"></video>"#))
            .collect();
        assert_eq!(entries_of(&players).len(), MAX_VIDEOS);
        let sources = players.replace("video", "source").replace("</source>", "");
        let m = media_of(&format!("<video>{sources}</video>"));
        assert_eq!(m.formats.len(), MAX_LINKS);
    }

    #[test]
    fn a_hostile_page_takes_no_longer_than_its_length() {
        // Anything that looks at all the places before for each one would
        // not end.
        let objects = |object: fn(usize) -> String| {
            let objects: Vec<_> = (0..40_000).map(object).collect();
            json_ld(&format!("[{}]", objects.join(",")))
        };
        let players: String = (0..MAX_VIDEOS)
            .map(|n| format!(r#"<video src="/{n}.mp4"></video>"#))
            .collect();
        for (what, page) in [
            (
                "one description",
                objects(|_| r#"{"@type":"VideoObject","a":1}"#.into()),
            ),
            (
                "one id",
                objects(|n| {
                    format!(r#"{{"@type":"VideoObject","@id":"v","contentUrl":"/{n}.mp4"}}"#)
                }),
            ),
            (
                "one id for all names",
                objects(|n| format!(r#"{{"@type":"VideoObject","@id":"v","name":"{n}"}}"#)),
            ),
            (
                "no links",
                objects(|n| format!(r#"{{"@type":"VideoObject","a":{n}}}"#)),
            ),
            (
                "links",
                objects(|n| format!(r#"{{"@type":"VideoObject","contentUrl":"/{n}.mp4"}}"#)),
            ),
            (
                "meta tags",
                players + &r#"<meta name="a" content="b">"#.repeat(40_000),
            ),
            (
                "manifests",
                (0..40_000)
                    .map(|n| format!("'http://a.test/{n}.m3u8'"))
                    .collect(),
            ),
        ] {
            let started = Instant::now();
            let _ = from_page(&page_url(), &page);
            let took = started.elapsed();
            assert!(took < Duration::from_secs(20), "{what}: {took:?}");
        }
    }

    /// A megabyte of `&` wherever a page has text or links. Reading on from
    /// each of them would take minutes.
    #[test]
    fn a_page_full_of_ampersands() {
        for part in ["&", "&notx", "&#", "&a="] {
            let many = part.repeat(1024 * 1024 / part.len());
            let title = html::unescape_text(&many);
            let m = media_of(&format!("<title>{many}</title><video src=/a.mp4></video>"));
            assert_eq!(m.title.chars().count(), MAX_TITLE, "{part}");
            assert!(title.starts_with(&m.title), "{part}");
            for page in [
                format!(r#"<meta property="og:title" content="{many}"><video src=/a.mp4></video>"#),
                format!(r#"<video src="/a.mp4?{many}" title="{many}"></video>"#),
                format!("<video src=/a.mp4?{many}></video>"),
                json_ld(&format!(
                    r#"{{"@type":"VideoObject","name":"{many}","contentUrl":"/a.mp4?{many}"}}"#
                )),
                format!(r#"<script>x = "https://a.test/v.m3u8?{many}"</script>"#),
            ] {
                assert_eq!(media_of(&page).formats.len(), 1, "{part}");
            }
        }
    }

    /// The title stands in front of the number of every video without a name.
    #[test]
    fn a_long_title_is_not_repeated_whole() {
        let players: String = (0..MAX_VIDEOS)
            .map(|n| format!(r#"<video src="/{n}.mp4"></video>"#))
            .collect();
        let title = "é".repeat(1024 * 1024);
        let all = entries_of(&format!("<title>{title}</title>{players}"));
        assert_eq!(all.len(), MAX_VIDEOS);
        let want = format!("{} (500)", "é".repeat(MAX_TITLE));
        let Some(PlaylistEntry::Media(last)) = all.last() else {
            panic!("expected media");
        };
        assert!(last.title == want, "{} bytes", last.title.len());
    }

    #[test]
    fn links_escaped_in_scripts() {
        for (text, plain) in [
            (r"https:\/\/a.test\/b", "https://a.test/b"),
            (r"a?b=1\u0026c\u003d2\u002Fd", "a?b=1&c=2/d"),
            (
                r"\n \\ \u00e9 \u005c \u+026 \u002 \x5c \x+2 \",
                r"\n \\ \u00e9 \u005c \u+026 \u002 \x5c \x+2 \",
            ),
            (
                r#"\"a\" \'b\' \u0022c\u0027 \x3cd\x3E"#,
                r#""a" 'b' "c' <d>"#,
            ),
            // A string in a string.
            (
                r#"{\\\"a\\\":\"https:\\\/\\\/a.test\\u002fb"#,
                r#"{"a":"https://a.test/b"#,
            ),
            (r"é\u00é \é", r"é\u00é \é"),
        ] {
            assert_eq!(unescape_script(text), plain);
        }
        let page = r#"<script>{"a":"https:\/\/x.test\/v.m3u8?a=1\u0026b=2"}</script>"#;
        assert_eq!(manifest_links(page), ["https://x.test/v.m3u8?a=1&b=2"]);
        let link = "https://x.test/v.m3u8";
        for page in [
            r#"<script>x = "{\"a\":\"https:\\\/\\\/x.test\\\/v.m3u8\"}"</script>"#,
            r#"<script>x = "{\u0022a\u0022:\u0022https:\/\/x.test\/v.m3u8\u0022}"</script>"#,
            r#"<div data-setup="{&quot;src&quot;:&quot;https://x.test/v.m3u8&quot;}"></div>"#,
            r#"<div data-setup='{&#34;src&#34;:&#34;https:\/\/x.test\/v.m3u8&#34;}'></div>"#,
        ] {
            assert_eq!(manifest_links(page), [link], "{page}");
        }
    }

    #[test]
    fn players_with_escaped_quotes() {
        for script in [
            r#"p.innerHTML = "<video poster=\"/p.jpg\"><source src=\"/a.mp4\" label=\"720p\"></video>""#,
            r#"p.innerHTML = '<video poster=\'/p.jpg\'><source src=\'/a.mp4\' label=\'720p\'></video>'"#,
            r#"x = {"html":"\u003cvideo poster=\u0022\/p.jpg\u0022\u003e\u003csource src=\u0022\/a.mp4\u0022 label=\u0022720p\u0022\u003e\u003c\/video\u003e"}"#,
        ] {
            let m = media_of(&format!("<title>T</title><script>{script}</script>"));
            assert_eq!(paths(&m), "/a.mp4", "{script}");
            assert_eq!(m.formats[0].height, Some(720), "{script}");
            assert_eq!(m.thumbnails[0].url.path(), "/p.jpg", "{script}");
        }
    }

    #[test]
    fn a_preview_is_not_the_music() {
        let page = |og_type: &str, more: &str| {
            format!(
                r#"<meta property="og:type" content="{og_type}"><meta property="og:title" content="T">
                   <meta property="og:audio" content="https://cdn.example/clip.mp3">
                   <meta property="og:audio:type" content="audio/mpeg">{more}"#
            )
        };
        for og_type in ["music.song", "music.album", "music.playlist", "Music.Song "] {
            let got = from_page(&page_url(), &page(og_type, ""));
            assert!(matches!(got, Err(ExtractError::NoMedia(_))), "{got:?}");
            // The same clip in other places.
            let object = json_ld(
                r#"{"@type":"AudioObject","name":"T","contentUrl":"https://cdn.example/clip.mp3"}"#,
            );
            let places = [
                r#"<meta name="twitter:player:stream" content="https://cdn.example/clip.mp3">"#,
                r#"<meta name="twitter:player:stream" content="http://cdn.example/clip.mp3">"#,
                r#"<audio src="https://cdn.example/clip.mp3#t=1"></audio>"#,
                r#"<audio><source src="//cdn.example/clip.mp3" type="audio/mpeg"></audio>"#,
                r#"<script>x = '<audio src="https://cdn.example/clip.mp3"></audio>'</script>"#,
                &object,
            ];
            for place in places.into_iter().chain([places.concat().as_str()]) {
                let got = from_page(&page_url(), &page(og_type, place));
                assert!(
                    matches!(got, Err(ExtractError::NoMedia(_))),
                    "{place}: {got:?}"
                );
                // What else the page has is offered.
                let song = format!(r#"{place}<audio src="/song.mp3"></audio>"#);
                let m = media_of(&page(og_type, &song));
                assert_eq!((m.title.as_str(), paths(&m)), ("T", "/song.mp3".to_owned()));
            }
        }
        for og_type in ["music.radio_station", "website", "article", ""] {
            let m = media_of(&page(og_type, ""));
            assert_eq!(paths(&m), "/clip.mp3", "{og_type}");
        }
    }

    #[test]
    fn a_clip_from_apples_shop_is_not_the_song() {
        let clip = "https://audio-ssl.itunes.apple.com/itunes-assets/AudioPreview126/v4/ab/cd/\
                    mzaf_1000000000000000001.plus.aac.ep.m4a";
        let object = |name: &str, link: &str| {
            json_ld(&format!(
                r#"{{"@type":"MusicRecording","name":"{name}","audio":{{
                    "@type":"AudioObject","name":"{name}","contentUrl":"{link}",
                    "duration":"PT3M34S"}}}}"#
            ))
        };
        let song = object("Song", clip);
        let player = format!(r#"<audio src="{clip}"></audio>"#);
        let og = format!(r#"<meta property="og:audio" content="{clip}">"#);
        let album = object("One", clip) + &object("Two", &clip.replace("0001", "0002"));
        for page in [
            &song,
            &player,
            &og,
            &[&*og, &player, &song].concat(),
            &album,
        ] {
            let got = from_page(&page_url(), page);
            assert!(matches!(got, Err(ExtractError::Drm)), "{page}: {got:?}");
        }
        // What else the page has is offered.
        let m = media_of(&[&*song, r#"<audio src="/song.mp3"></audio>"#].concat());
        assert_eq!((m.title.as_str(), paths(&m)), ("Song", "/song.mp3".into()));
        let m = media_of(&(album + r#"<video src="/interview.mp4" title="Talk"></video>"#));
        assert_eq!(
            (m.title.as_str(), paths(&m)),
            ("Talk", "/interview.mp4".into())
        );
        // Files of others that are called like it.
        for link in [
            "https://cdn.example/AudioPreview126/a.m4a",
            "https://itunes.apple.com.example/AudioPreview126/a.m4a",
            "https://audio-ssl.itunes.apple.com/itunes-assets/Podcasts126/a.m4a",
        ] {
            assert_eq!(
                media_of(&object("Song", link)).formats[0].url.as_str(),
                link
            );
        }
    }

    #[test]
    fn embedded_player_redirects() {
        let page = r#"<meta property="og:video" content="https://player.example/embed/9">
                      <meta property="og:video:type" content="text/html">"#;
        match from_page(&page_url(), page) {
            Ok(Extraction::Redirect(u)) => assert_eq!(u.as_str(), "https://player.example/embed/9"),
            other => panic!("expected redirect, got {other:?}"),
        }
    }

    #[test]
    fn page_media_carries_a_referer() {
        let page = Url::parse("https://me:pw@site.example/watch?v=42#t=9").expect("url");
        let Ok(Extraction::Media(m)) = from_page(&page, r#"<video src="/a.mp4">"#) else {
            panic!("expected media");
        };
        assert_eq!(
            m.http_headers.get("Referer").map(String::as_str),
            Some("https://site.example/watch?v=42")
        );
    }

    /// What the app takes of a page's only video without being asked.
    fn default_of(info: &MediaInfo) -> &Format {
        let selector = Selector::parse(DEFAULT_SELECTOR).expect("selector");
        match selector.select(&info.formats, info.duration_ms) {
            Some(Selection::Single(format)) => format,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn the_best_of_several_sources_is_the_default() {
        use FormatKind::{Muxed, VideoOnly};
        let mp4 = r#"video/mp4; codecs="avc1.42E01E, mp4a.40.2""#;
        let silent = r#"video/mp4; codecs="avc1.42E01E""#;
        for (sources, best, kind, size) in [
            // Nothing is said: a browser plays the first.
            (
                [r#"src="/a.mp4""#, r#"src="/b.mp4""#],
                "/a.mp4",
                Muxed,
                (None, None),
            ),
            (
                [
                    &format!(r#"src="/a.mp4" type='{mp4}' data-width="640" data-height="360""#),
                    &format!(r#"src="/b.mp4" type='{silent}' data-width="320" data-height="180""#),
                ],
                "/a.mp4",
                Muxed,
                (Some(640), Some(360)),
            ),
            // Sound counts before size, in either order.
            (
                [
                    &format!(r#"src="/a.mp4" type='{mp4}' label="360p""#),
                    &format!(r#"src="/b.mp4" type='{silent}' label="1080p""#),
                ],
                "/a.mp4",
                Muxed,
                (None, Some(360)),
            ),
            (
                [
                    &format!(r#"src="/b.mp4" type='{silent}' label="1080p""#),
                    &format!(r#"src="/a.mp4" type='{mp4}' label="360p""#),
                ],
                "/a.mp4",
                Muxed,
                (None, Some(360)),
            ),
            (
                [
                    r#"src="/a.webm" type='video/webm; codecs="vp8, opus"'"#,
                    r#"src="/b.mov" type='video/quicktime; codecs="avc1.42E01E"'"#,
                ],
                "/a.webm",
                Muxed,
                (None, None),
            ),
            (
                [
                    r#"src="/a.mp4" label="720p""#,
                    r#"src="/b.mp4" label="360p""#,
                ],
                "/a.mp4",
                Muxed,
                (None, Some(720)),
            ),
            (
                [
                    r#"src="/a.mp4" label="480p""#,
                    r#"src="/b.mp4" label="1080p""#,
                ],
                "/b.mp4",
                Muxed,
                (None, Some(1080)),
            ),
            (
                [
                    r#"src="/a.webm" data-width="640" data-height="360""#,
                    r#"src="/b.webm" data-width="1920" data-height="1080""#,
                ],
                "/b.webm",
                Muxed,
                (Some(1920), Some(1080)),
            ),
            // One with a size before one without.
            (
                [r#"src="/a.mp4" res="720""#, r#"src="/b.mp4""#],
                "/a.mp4",
                Muxed,
                (None, Some(720)),
            ),
            // A width alone is a size as well.
            (
                [
                    r#"src="/s.mp4" data-width="640""#,
                    r#"src="/l.mp4" data-width="1920""#,
                ],
                "/l.mp4",
                Muxed,
                (Some(1920), Some(1080)),
            ),
            (
                [
                    r#"src="/l.webm" data-width="1920""#,
                    r#"src="/s.mp4" label="360p""#,
                ],
                "/l.webm",
                Muxed,
                (Some(1920), Some(1080)),
            ),
            // Words tell the better one, also beside numbers.
            (
                [r#"src="/a.mp4" label="SD""#, r#"src="/b.mp4" label="HD""#],
                "/b.mp4",
                Muxed,
                (None, Some(720)),
            ),
            (
                [
                    r#"src="/hd.mp4" label="HD""#,
                    r#"src="/l.mp4" label="360p""#,
                ],
                "/hd.mp4",
                Muxed,
                (None, Some(720)),
            ),
            (
                [
                    r#"src="/hd.mp4" label="HD""#,
                    r#"src="/l.mp4" label="1080p""#,
                ],
                "/l.mp4",
                Muxed,
                (None, Some(1080)),
            ),
            // Of two that are the same, nobody asks what the word stands for.
            (
                [r#"src="/a.mp4" label="HD""#, r#"src="/b.mp4" label="HD""#],
                "/a.mp4",
                Muxed,
                (None, None),
            ),
            // All without sound.
            (
                [
                    r#"src="/a.webm" type="video/webm; codecs=vp9" size="720""#,
                    r#"src="/b.webm" type="video/webm; codecs=vp9" size="480""#,
                ],
                "/a.webm",
                VideoOnly,
                (None, Some(720)),
            ),
        ] {
            let [one, two] = sources;
            let page = format!("<video><source {one}><source {two}></video>");
            let m = media_of(&page);
            let format = default_of(&m);
            assert_eq!(format.url.path(), best, "{page}");
            assert_eq!(format.kind, kind, "{page}");
            assert_eq!((format.width, format.height), size, "{page}");
            assert_eq!(m.formats.last(), Some(format), "listed worst to best");
        }

        // The encodings of a JSON-LD object.
        let m = media_of(&json_ld(
            r#"{"@type":"VideoObject","width":320,"contentUrl":"/s.mp4","encoding":[
                {"@type":"MediaObject","contentUrl":"/l.mp4","width":1920}]}"#,
        ));
        assert_eq!(default_of(&m).url.path(), "/l.mp4");
    }

    /// The first source is listed as the best. Between files that are as good
    /// as each other the selector takes MP4, which plays everywhere.
    #[test]
    fn mp4_is_the_default_between_equal_sources() {
        for types in [
            ["video/webm", "video/mp4"],
            [
                "video/webm; codecs=&quot;vp9, opus&quot;",
                "video/mp4; codecs=&quot;avc1.42E01E, mp4a.40.2&quot;",
            ],
        ] {
            let [webm, mp4] = types;
            let webm = format!(r#"<source src="/a.webm" type="{webm}">"#);
            let mp4 = format!(r#"<source src="/b.mp4" type="{mp4}">"#);
            let m = media_of(&format!("<video>{webm}{mp4}</video>"));
            assert_eq!(paths(&m), "/b.mp4 /a.webm");
            assert_eq!(default_of(&m).url.path(), "/b.mp4");
            let m = media_of(&format!("<video>{mp4}{webm}</video>"));
            assert_eq!(default_of(&m).url.path(), "/b.mp4");
        }
        // A size that differs goes before that.
        let m = media_of(
            r#"<video><source src="/a.webm" label="720p"><source src="/b.mp4" label="480p">"#,
        );
        assert_eq!(default_of(&m).url.path(), "/a.webm");
    }

    #[test]
    fn codecs_of_a_source_are_those_of_its_format() {
        let m = media_of(
            r#"<video width="320" height="180" title="Best of 1080p">
               <source src="/a.webm" type='video/webm; codecs="vp9, opus"'>
               <source src="/b.mov" type='video/quicktime; codecs="mp4v"'></video>"#,
        );
        let codecs = |f: &Format| (f.vcodec.clone(), f.acodec.clone());
        let some = |codec: &str| Some(codec.to_owned());
        assert_eq!(paths(&m), "/b.mov /a.webm");
        assert_eq!(codecs(&m.formats[0]), (some("mp4v"), None));
        assert_eq!(codecs(&m.formats[1]), (some("vp9"), some("opus")));
        // What the player says is no size of a file.
        assert!(
            m.formats
                .iter()
                .all(|f| (f.width, f.height) == (None, None))
        );
    }

    #[test]
    fn a_size_belongs_to_the_link_it_is_said_of() {
        let ld = |links: &str| {
            json_ld(&format!(
                r#"{{"@type":"VideoObject","name":"A","width":"4000 px","height":2250,{links}}}"#
            ))
        };
        let sizes = |page: &str| -> Vec<(String, Option<u32>, Option<u32>)> {
            let formats = media_of(page).formats.into_iter();
            formats
                .map(|f| (f.url.path().to_owned(), f.width, f.height))
                .collect()
        };
        let file = |path: &str, width, height| (path.to_owned(), width, height);
        let page = ld(r#""contentUrl":"/big.webm","encoding":[
            {"@type":"MediaObject","contentUrl":"/small.webm","height":360},
            {"@type":"MediaObject","contentUrl":"/other.webm"}]"#);
        let source = r#"<video><source src="/sd.webm" label="480p"><source src="/x.webm"></video>"#;
        assert_eq!(
            sizes(&(page + source)),
            [
                file("/other.webm", None, None),
                file("/x.webm", None, None),
                file("/small.webm", None, Some(360)),
                file("/sd.webm", None, Some(480)),
                file("/big.webm", Some(4000), Some(2250)),
            ]
        );
        // Of two files nobody says which has it.
        let page = ld(r#""contentUrl":["/a.mp4","/b.mp4"]"#);
        assert_eq!(
            sizes(&page),
            [file("/b.mp4", None, None), file("/a.mp4", None, None)]
        );

        // One file in two places: the player knows it better than the tags
        // for other sites, which often give the size of the player.
        let og = r#"<meta property="og:video" content="/a.mp4">
            <meta property="og:video:width" content="640">
            <meta property="og:video:height" content="360">"#;
        let labelled = r#"<video><source src="/a.mp4" label="1080p"></video>"#;
        let plain = r#"<video src="/a.mp4"></video>"#;
        assert_eq!(
            sizes(&(og.to_owned() + labelled)),
            [file("/a.mp4", None, Some(1080))]
        );
        assert_eq!(
            sizes(&(og.to_owned() + plain)),
            [file("/a.mp4", Some(640), Some(360))]
        );
    }

    #[test]
    fn a_word_does_not_replace_a_size() {
        let og = r#"<meta property="og:video" content="/a.mp4">
            <meta property="og:video:width" content="1920">
            <meta property="og:video:height" content="1080">"#;
        let ld = json_ld(
            r#"{"@type":"VideoObject","name":"A","contentUrl":"/a.mp4",
                "width":1920,"height":1080}"#,
        );
        let full = (Some(1920), Some(1080));
        for (page, sources, others) in [
            // The better file is behind the other one in the player.
            (
                og,
                r#"<source src="/b.mp4" label="720p"><source src="/a.mp4" label="HD">"#,
                vec![("/b.mp4", Some(720))],
            ),
            (&ld, r#"<source src="/a.mp4" label="HD">"#, vec![]),
            // One word against another must not make the best file 720 high.
            (
                &ld,
                r#"<source src="/a.mp4" label="HD"><source src="/b.mp4" label="SD">"#,
                vec![("/b.mp4", Some(480))],
            ),
            (og, r#"<source src="/a.mp4" label="1080p">"#, vec![]),
        ] {
            let m = media_of(&format!("{page}<video>{sources}</video>"));
            let best = default_of(&m);
            assert_eq!(best.url.path(), "/a.mp4", "{sources}");
            assert_eq!((best.width, best.height), full, "{sources}");
            let rest = m.formats.iter().filter(|f| f.url != best.url);
            let rest: Vec<_> = rest.map(|f| (f.url.path(), f.height)).collect();
            assert_eq!(rest, others, "{sources}");
        }
    }

    #[test]
    fn ogg_by_its_type() {
        for (source, kind, ext) in [
            (r#"src="/a.ogg" type="video/ogg""#, FormatKind::Muxed, "ogg"),
            (
                r#"src="/a.ogg" type='Video/Ogg; codecs="theora, vorbis"'"#,
                FormatKind::Muxed,
                "ogg",
            ),
            (
                r#"src="/a.ogg" type="audio/ogg""#,
                FormatKind::AudioOnly,
                "ogg",
            ),
            (r#"src="/a.ogg""#, FormatKind::AudioOnly, "ogg"),
            (r#"src="/a.ogv""#, FormatKind::Muxed, "ogv"),
            (
                r#"src="/play?id=1" type="video/ogg""#,
                FormatKind::Muxed,
                "ogv",
            ),
        ] {
            let m = media_of(&format!("<video><source {source}></video>"));
            let f = &m.formats[0];
            assert_eq!((f.kind, f.ext.as_str()), (kind, ext), "{source}");
        }
    }

    #[test]
    fn relative_links_start_from_the_base() {
        let markup = r#"<meta property="og:title" content="T">
            <meta property="og:video" content="og.mp4">
            <meta property="og:image" content="og.jpg">
            <video src="rel.mp4?x=1" poster="p.jpg"><source src="hls/master.m3u8">
            <source src="/root.mp4"><source src="https://cdn.example/abs.mp4"><source src=""></video>"#;
        for (base, start) in [
            ("https://media.example/f/", "https://media.example/f/"),
            (
                "https://media.example/f/index.html",
                "https://media.example/f/",
            ),
            ("//media.example/f/", "https://media.example/f/"),
            ("/f/", "https://site.example/f/"),
            ("../f/", "https://site.example/f/"),
            ("f/", "https://site.example/watch/f/"),
            // No base for links, and the same as none.
            ("", "https://site.example/watch/"),
            ("data:text/html,x", "https://site.example/watch/"),
        ] {
            let page = format!(r#"<base target="_top"><base href="{base}">{markup}"#);
            let m = media_of(&page);
            let root = Url::parse(start).expect("url").join("/").expect("root");
            let mut links: Vec<_> = m.formats.iter().map(|f| f.url.to_string()).collect();
            links.sort();
            let mut want = vec![
                format!("{start}og.mp4"),
                format!("{start}rel.mp4?x=1"),
                format!("{start}hls/master.m3u8"),
                format!("{root}root.mp4"),
                "https://cdn.example/abs.mp4".to_owned(),
            ];
            want.sort();
            assert_eq!(links, want, "{base}");
            let pictures: Vec<_> = m.thumbnails.iter().map(|t| t.url.to_string()).collect();
            assert_eq!(
                pictures,
                [format!("{start}og.jpg"), format!("{start}p.jpg")],
                "{base}"
            );
            // The page itself stays where it is.
            assert_eq!(m.webpage_url, page_url());
            let referer = m.http_headers.get("Referer").map(String::as_str);
            assert_eq!(referer, Some("https://site.example/watch/42"));
        }
        // A link to the page is no video, whatever the base.
        let page = r#"<base href="/f/">
            <meta property="twitter:player" content="https://site.example/watch/42#play">"#;
        let got = from_page(&page_url(), page);
        assert!(matches!(got, Err(ExtractError::NoMedia(_))), "{got:?}");
        let page = r#"<base href="/f/">"#.to_owned()
            + &json_ld(r#"{"@type":"VideoObject","embedUrl":"embed/1"}"#);
        let got = from_page(&page_url(), &page);
        assert!(
            matches!(&got, Ok(Extraction::Redirect(to)) if to.path() == "/f/embed/1"),
            "{got:?}"
        );
    }

    #[test]
    fn audio_types_are_audio_only() {
        let m = media_of(
            r#"<video><source src="/a.webm" type="audio/webm">
               <source src="/v.webm" type="video/webm"></video>"#,
        );
        let kinds: Vec<_> = m.formats.iter().map(|f| (f.ext.as_str(), f.kind)).collect();
        assert_eq!(paths(&m), "/v.webm /a.webm");
        assert_eq!(
            kinds,
            [("webm", FormatKind::Muxed), ("webm", FormatKind::AudioOnly)]
        );
    }

    #[test]
    fn players_that_are_not_on_the_page() {
        let script =
            r#"<script>show('<video><source src="/b.mp4" type="video/mp4"></video>')</script>"#;
        let paths = |page: &str| -> Vec<String> {
            let formats = media_of(page).formats;
            formats.iter().map(|f| f.url.path().to_owned()).collect()
        };
        // A template in a script says nothing beside a real player, but it is
        // better than nothing.
        let player = r#"<!-- <video src="/old.mp4"> --><video src="/a.mp4"></video>"#;
        assert_eq!(paths(&format!("{player}{script}")), ["/a.mp4"]);
        assert_eq!(paths(script), ["/b.mp4"]);
        // A pattern is no second player beside the one with a link.
        let embed = r#"<meta property="og:video" content="https://p.example/e/1">
            <meta property="og:video:type" content="text/html">"#;
        let pattern = r#"<script>x = '<video src="' + link + '"></video>'</script>"#;
        assert_eq!(paths(&[embed, pattern, script].concat()), ["/b.mp4"]);

        let template = |link: &str| format!(r#"<template><video src="{link}"></video></template>"#);
        let page = template("{{ url }}.mp4") + player;
        assert_eq!(paths(&page), ["/a.mp4"]);
        assert_eq!(paths(&template("/c.mp4")), ["/c.mp4"]);
    }

    #[test]
    fn a_player_that_a_script_fills_is_one_player() {
        let title = "<title>T</title>";
        let object = |links: &str| {
            json_ld(&format!(
                r#"{{"@type":"VideoObject","name":"Main","duration":"PT60S"{links}}}"#
            ))
        };
        let embed = object(r#","embedUrl":"/embed/42""#);
        let og = r#"<meta property="og:title" content="Main">
            <meta property="og:video" content="https://p.example/e/1">
            <meta property="og:video:type" content="text/html">"#;
        let empty = r#"<video id="p" poster="/p.jpg"></video>"#;
        let script = |markup: &str| {
            format!("<script>document.getElementById('p').innerHTML = `{markup}`</script>")
        };
        let source = |link: &str| format!(r#"<source src="{link}" type="video/mp4">"#);
        let element = r#"<video src="/main.mp4"></video>"#;
        let main = source("/main.mp4");

        for fill in [
            script(&main),
            script(element),
            format!("<template>{main}</template>"),
            format!("<template>{element}</template>"),
        ] {
            for says in [&embed, &object(""), og, &[og, &embed].concat()] {
                // Where the page has no player, the script writes a whole one.
                for player in [empty, ""] {
                    let m = media_of(&[title, says, player, &fill].concat());
                    assert_eq!(
                        (m.title.as_str(), paths(&m).as_str()),
                        ("Main", "/main.mp4")
                    );
                    if says != og {
                        assert_eq!(m.duration_ms, Some(60_000));
                    }
                    assert_eq!(m.thumbnails.len(), usize::from(!player.is_empty()));
                }
            }
        }

        // Written one by one, the sources are still those of one player.
        let (hd, sd) = (script(&source("/hd.mp4")), script(&source("/sd.mp4")));
        let m = media_of(&[title, &embed, empty, &hd, &sd].concat());
        assert_eq!(paths(&m), "/sd.mp4 /hd.mp4");
        assert_eq!(m.duration_ms, Some(60_000));
        // Of two players nobody says whose they are.
        let page = [title, &empty.repeat(2), &hd, &sd].concat();
        assert_eq!(listed(&page), ["T (1): /hd.mp4", "T (2): /sd.mp4"]);
        // And the second is still there when a script fills one of two.
        let page = [title, &embed, &empty.repeat(2), &hd].concat();
        assert_eq!(
            listed(&page),
            ["https://site.example/embed/42", "T (2): /hd.mp4"]
        );
        // Whole players in a script are as many videos.
        let two = script(&(element.to_owned() + r#"<video src="/b.mp4"></video>"#));
        for player in [empty, ""] {
            assert_eq!(
                listed(&[title, player, &two].concat()),
                ["T (1): /main.mp4", "T (2): /b.mp4"]
            );
        }
    }

    #[test]
    fn no_media() {
        assert!(matches!(
            from_page(&page_url(), "<html><title>Blog</title><p>text</p></html>"),
            Err(ExtractError::NoMedia(_))
        ));
    }
}
