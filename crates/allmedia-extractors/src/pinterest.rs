//! Pinterest pins (pinterest.com, pin.it). See `docs/extractors/pinterest.md`.

use allmedia_extract::{
    BoxFuture, ExtractCx, ExtractError, Extraction, Extractor, PatchSet, Url, host_matches,
    types::{Author, FileInfo, Format, MediaInfo, Playlist, PlaylistEntry, Protocol},
    util::{
        TITLE_CHARS, ext_from_url, link, month_number, new_format, new_media, new_thumbnail,
        small_number, text, title_from_text, unix_time,
    },
};
use serde_json::{Value, json};

use crate::{items, names::pinterest as name, streams};

const ID: &str = "pinterest";

/// Defaults for values kept in the [`PatchSet`].
const API_BASE: &str = "https://www.pinterest.com";
const FIELD_SET: &str = "unauth_react_main_pin";
/// The page of the site's own web app that the request claims to come from.
/// Without one the site answers 403.
const HANDLER: &str = "www/pin/[id].js";
const HANDLER_HEADER: &str = "X-Pinterest-PWS-Handler";

/// Pinterest pins (pinterest.com, pin.it): videos, pictures and players of
/// other sites.
#[derive(Debug, Clone, Copy, Default)]
pub struct Pinterest;

/// The pin exists, so "not found" would be wrong.
const VEILED: ExtractError =
    ExtractError::NotSupported("Pinterest links with an id that starts with e1_");
const PROFILES: ExtractError = ExtractError::NotSupported("Pinterest profiles");
const BOARDS: ExtractError = ExtractError::NotSupported("Pinterest boards");
const IDEAS: ExtractError = ExtractError::NotSupported("Pinterest ideas pages");

/// First parts of a path that could be the name of an account, and are pages
/// of the site itself.
const SITE_PAGES: &[&str] = &[
    "about",
    "addboard",
    "admin",
    "amp",
    "autocomplete",
    "board",
    "bookmarklet",
    "business",
    "categories",
    "communities",
    "community",
    "connect",
    "conversation",
    "conversations",
    "create_pin",
    "creator_hub",
    "discover",
    "edit",
    "editorial",
    "email",
    "engagement",
    "explore",
    "facebook",
    "homefeed",
    "ideas",
    "invite",
    "invited",
    "join",
    "login",
    "logout",
    "news_hub",
    "notifications",
    "oauth",
    "offsite",
    "password",
    "pin",
    "place",
    "prefs",
    "quiz",
    "register",
    "resource",
    "search",
    "secure",
    "settings",
    "shop_pins",
    "signup",
    "socialmanager",
    "source",
    "sso",
    "story_feed",
    "story_pins",
    "theme",
    "today",
    "topics",
    "unlink",
    "website",
    "welcome",
];

/// What a Pinterest link points at.
#[derive(Debug, PartialEq, Eq)]
enum Link {
    /// The pin with this id.
    Pin(String),
    /// A pin named by the kind of id that signed-out visitors see in search
    /// results. The pin request doesn't know these.
    Veiled,
    /// A `pin.it` link, which redirects to a pin (or to something else).
    Short,
    /// The page of an account: its boards and pins.
    Profile,
    /// A board of an account, or a section of one.
    Board,
    /// Pins the site picked, about everything or about one topic. The page has
    /// a video that is part of its looks.
    Ideas,
}

fn classify(url: &Url) -> Option<Link> {
    if !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    let host = url.host_str()?;
    let parts: Vec<&str> = url.path_segments()?.filter(|s| !s.is_empty()).collect();
    if matches!(host, "pin.it" | "www.pin.it") {
        return match parts.as_slice() {
            [code] if code.bytes().all(|b| b.is_ascii_alphanumeric()) => Some(Link::Short),
            _ => None,
        };
    }
    if !is_pinterest(host) {
        return None;
    }
    // Shared links go on after the id: `/pin/<id>/sent/`.
    match parts.as_slice() {
        ["pin", name, ..] if name.starts_with("e1_") => Some(Link::Veiled),
        ["pin", name, ..] => pin_id(name).map(Link::Pin),
        // The second one forwards to the first.
        ["ideas" | "today", ..] if is_main_site(host) => Some(Link::Ideas),
        [name, page @ ..] if is_main_site(host) && is_account(name) => match page {
            [] | ["pins" | "boards"] => Some(Link::Profile),
            // The tabs of a profile: `_created`, `_saved`.
            [tab] if tab.starts_with('_') => Some(Link::Profile),
            [_] | [_, _] => Some(Link::Board),
            _ => None,
        },
        _ => None,
    }
}

/// Whether accounts have their pages on this host: the bare domain, `www.` or
/// a country's `de.`, but not `help.` or `business.`.
fn is_main_site(host: &str) -> bool {
    let Some((sub, _)) = host.split_once("pinterest.") else {
        return false;
    };
    let sub = sub.trim_end_matches('.');
    matches!(sub, "" | "www") || (sub.len() == 2 && sub.bytes().all(|b| b.is_ascii_alphabetic()))
}

/// Whether this can be the name of an account: 3 to 30 letters, digits and
/// underscores.
fn is_account(name: &str) -> bool {
    (3..=30).contains(&name.len())
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        && !SITE_PAGES.contains(&name.to_ascii_lowercase().as_str())
}

/// The id in `<id>` or `<words-of-the-title>--<id>`.
fn pin_id(name: &str) -> Option<String> {
    let id = name.rsplit_once("--").map_or(name, |(_, id)| id);
    (!id.is_empty() && id.bytes().all(|b| b.is_ascii_digit())).then(|| id.to_owned())
}

/// `pinterest.<tld>` with any subdomain, where the TLD is `com`, `info`, a
/// country (`de`) or a country's commercial zone (`co.uk`, `com.au`).
fn is_pinterest(host: &str) -> bool {
    let labels: Vec<&str> = host.split('.').collect();
    let country = |s: &str| s.len() == 2 && s.bytes().all(|b| b.is_ascii_alphabetic());
    match labels.as_slice() {
        [.., "pinterest", "com" | "info"] => true,
        [.., "pinterest", tld] => country(tld),
        [.., "pinterest", "co" | "com", tld] => country(tld),
        _ => false,
    }
}

impl Extractor for Pinterest {
    fn id(&self) -> &'static str {
        ID
    }

    fn matches(&self, url: &Url) -> bool {
        classify(url).is_some()
    }

    fn refuses(&self, url: &Url) -> bool {
        matches!(
            classify(url),
            Some(Link::Veiled | Link::Profile | Link::Board | Link::Ideas)
        )
    }

    fn extract<'a>(
        &'a self,
        cx: &'a ExtractCx,
        url: &'a Url,
    ) -> BoxFuture<'a, Result<Extraction, ExtractError>> {
        Box::pin(async move {
            let id = match classify(url) {
                Some(Link::Pin(id)) => id,
                Some(Link::Short) => {
                    // Only where it leads matters, not the page.
                    let response = cx.get(url, &[]).await.map_err(explain)?;
                    behind_short_link(response.url())?
                }
                Some(Link::Veiled) => return Err(VEILED),
                Some(Link::Profile) => return Err(PROFILES),
                Some(Link::Board) => return Err(BOARDS),
                Some(Link::Ideas) => return Err(IDEAS),
                None => return Err(ExtractError::Unsupported(url.clone())),
            };
            let request = pin_request(&id, cx.patches())?;
            let headers = [(HANDLER_HEADER, cx.patches().str(ID, name::handler, HANDLER))];
            let reply: Value = cx.get_json(ID, &request, &headers).await.map_err(explain)?;
            streams::open(cx, from_reply(&reply, &id)?).await
        })
    }
}

/// The pin a short link led to. A code that doesn't exist leads to the
/// site's front page.
fn behind_short_link(target: &Url) -> Result<String, ExtractError> {
    match classify(target) {
        Some(Link::Pin(id)) => Ok(id),
        Some(Link::Veiled) => Err(VEILED),
        Some(Link::Profile) => Err(PROFILES),
        Some(Link::Board) => Err(BOARDS),
        Some(Link::Ideas) => Err(IDEAS),
        _ if target.path().len() > 1 => {
            Err(ExtractError::NotSupported("Pinterest boards and profiles"))
        }
        _ => Err(ExtractError::NotFound),
    }
}

fn pin_request(id: &str, patches: &PatchSet) -> Result<Url, ExtractError> {
    let base = patches
        .str(ID, name::api_base, API_BASE)
        .trim_end_matches('/');
    let mut url = Url::parse(&format!("{base}/resource/PinResource/get/"))
        .map_err(|e| ExtractError::parse(ID, format!("api_base: {e}")))?;
    let field_set = patches.str(ID, name::field_set, FIELD_SET);
    let data = json!({ "options": { "field_set_key": field_set, "id": id } });
    url.query_pairs_mut().append_pair("data", &data.to_string());
    Ok(url)
}

fn explain(e: ExtractError) -> ExtractError {
    e.http_status().and_then(refusal).unwrap_or(e)
}

/// What a status means, whether it is the reply's own or stated inside it.
fn refusal(status: u16) -> Option<ExtractError> {
    Some(match status {
        401 => ExtractError::LoginRequired,
        // Also the answer when the site no longer likes how we ask.
        403 => ExtractError::Refused(
            "Pinterest turned the request down, the pin may need signing in".into(),
        ),
        404 => ExtractError::NotFound,
        429 => ExtractError::RateLimited,
        _ => return None,
    })
}

/// One thing to download on a pin.
#[derive(Debug)]
enum Item {
    Video(Video),
    Picture(Url),
}

#[derive(Debug)]
struct Video {
    formats: Vec<Format>,
    duration_ms: Option<u64>,
    thumbnail: Option<Url>,
}

/// Reads the pin from the reply to a pin request. No I/O.
fn from_reply(reply: &Value, id: &str) -> Result<Extraction, ExtractError> {
    let response = &reply["resource_response"];
    if let Some(status) = response["error"]["http_status"].as_u64() {
        return Err(u16::try_from(status)
            .ok()
            .and_then(refusal)
            .unwrap_or_else(|| ExtractError::parse(ID, format!("error {status}"))));
    }
    let pin = &response["data"];
    if pin["id"].is_null() {
        return Err(ExtractError::parse(ID, "no pin in the reply"));
    }
    let page = Url::parse(&format!("https://www.pinterest.com/pin/{id}/"))
        .map_err(|e| ExtractError::parse(ID, format!("pin id: {e}")))?;

    let mut items = items(pin);
    if items.iter().all(|i| matches!(i, Item::Picture(_)))
        && let Some(player) = other_sites_player(pin)
    {
        return Ok(Extraction::Redirect(player));
    }
    let title = title(pin).unwrap_or_else(|| format!("Pinterest pin {id}"));
    match items.len() {
        0 => Err(ExtractError::NoMedia(page)),
        1 => Ok(match items.remove(0) {
            Item::Video(video) => Extraction::Media(Box::new(media(pin, id, title, page, video))),
            Item::Picture(url) => {
                let ext = ext_from_url(&url).unwrap_or_else(|| "jpg".into());
                let name = items::picture_name(&title, id, &ext);
                Extraction::File(Box::new(FileInfo::new(ID, name, url, page)))
            }
        }),
        _ => {
            let entries = (1..).zip(items).map(|(n, item)| match item {
                Item::Picture(url) => PlaylistEntry::link(url),
                Item::Video(video) => {
                    let title = format!("{title} ({n})");
                    PlaylistEntry::Media(Box::new(media(pin, id, title, page.clone(), video)))
                }
            });
            let mut entries: Vec<_> = entries.collect();
            items::tell_apart(&mut entries);
            Ok(Extraction::Playlist(Playlist {
                extractor: ID.into(),
                id: id.to_owned(),
                title: Some(title),
                webpage_url: page,
                entries,
                left_out: vec![],
            }))
        }
    }
}

/// What the pin holds: the slots of a carousel, the pages of a story, or
/// the one video or picture.
fn items(pin: &Value) -> Vec<Item> {
    let slots: Vec<Item> = pin["carousel_data"]["carousel_slots"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|slot| {
            video(&slot["videos"]["video_list"])
                .map(Item::Video)
                .or_else(|| largest_picture(&slot["images"]).map(Item::Picture))
        })
        .collect();
    if slots.len() > 1 {
        return slots;
    }
    let pages: Vec<Item> = pin["story_pin_data"]["pages"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(story_page)
        .collect();
    if pages.len() > 1 {
        return pages;
    }
    // A single item is described best by the pin itself; its picture comes
    // in the original size there.
    video(&pin["videos"]["video_list"])
        .map(Item::Video)
        .or_else(|| {
            pages
                .into_iter()
                .chain(slots)
                .find(|i| matches!(i, Item::Video(_)))
        })
        .or_else(|| largest_picture(&pin["images"]).map(Item::Picture))
        .into_iter()
        .collect()
}

/// The videos on a story page, or its picture if it has none.
fn story_page(page: &Value) -> Vec<Item> {
    let videos: Vec<Item> = page["blocks"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|block| video(&block["video"]["video_list"]))
        .map(Item::Video)
        .collect();
    if videos.is_empty() {
        return largest_picture(&page["image"]["images"])
            .map(Item::Picture)
            .into_iter()
            .collect();
    }
    videos
}

fn video(list: &Value) -> Option<Video> {
    let mut variants: Vec<(&String, &Value, Url)> = list
        .as_object()?
        .iter()
        .filter_map(|(key, v)| Some((key, v, link(&v["url"])?)))
        .collect();
    // Worst to best. Streams come before files, which download today. The
    // numbered V_EXP encodings get better with the number, and state the size
    // of the upload whatever their own, so on a tie the full one goes last.
    variants.sort_by_key(|(key, v, url)| {
        (
            !is_stream(key, url),
            v["height"].as_u64(),
            encoding(key).is_none(),
            encoding(key),
            key.as_str(),
        )
    });

    // Of several streams, the one listed first is opened.
    let streams = variants.partition_point(|(key, _, url)| is_stream(key, url));
    variants[..streams].reverse();

    let mut formats: Vec<Format> = Vec::new();
    for (key, v, url) in &variants {
        let id = key.to_ascii_lowercase();
        if is_stream(key, url) {
            // Its qualities have sizes of their own; the ones stated here are
            // those of the upload.
            if formats.iter().any(|f| f.url == *url) {
                continue;
            }
            formats.push(Format {
                protocol: if ext_from_url(url).as_deref() == Some("mpd") {
                    Protocol::Dash
                } else {
                    Protocol::Hls
                },
                ..new_format(id, url.clone(), "mp4")
            });
        } else {
            // Two names for one file: keep the later, better one.
            formats.retain(|f| f.url != *url);
            let ext = ext_from_url(url).unwrap_or_else(|| "mp4".into());
            // The size stated is that of the upload, not of this file.
            let (width, height) = size(&v["width"])
                .zip(size(&v["height"]))
                .and_then(|upload| file_size(url, upload))
                .unzip();
            formats.push(Format {
                width,
                height,
                ..new_format(id, url.clone(), &ext)
            });
        }
    }
    (!formats.is_empty()).then(|| Video {
        formats,
        duration_ms: variants
            .iter()
            .find_map(|(_, v, _)| v["duration"].as_f64())
            .filter(|d| *d > 0.0)
            .map(|d| d.round() as u64),
        thumbnail: variants.iter().find_map(|(_, v, _)| link(&v["thumbnail"])),
    })
}

/// The hash that a video is filed under. All its files are called after it,
/// also `<hash>_720w.mp4`, and are in folders called after its first letters:
/// `0a/1b/2c/0a1b2c...`. The reply has no other id for one of several videos.
fn hash(url: &Url) -> Option<&str> {
    let mut parts = url.path_segments()?.rev();
    let hash = parts.next()?.split(['_', '.']).next()?;
    let (third, second, first) = (parts.next()?, parts.next()?, parts.next()?);
    let start = [first, second, third].concat();
    (!start.is_empty() && hash.starts_with(&start)).then_some(hash)
}

/// The pixel size of the file behind `url`, where its address tells.
/// `upload` is the size the site states, which is that of what was uploaded.
///
/// Two kinds of address give the width of a copy: `<hash>_720w.mp4`, and
/// `/iht/720p/<hash>.mp4`, which is 720 wide for an upright video (no wide
/// one was seen). The height follows from the shape, but only if it comes out
/// as an even whole number: otherwise the site picks another size nearby, as
/// 736 by 414 for a `_720w` copy of 1920 by 1080. Files under `/mc/720p/` come
/// in the upload's size, scaled to 720, or smaller still, and nothing in the
/// reply tells which. A wrong size is worse than none, so these get none here;
/// beside a stream, the best file is asked for its own.
fn file_size(url: &Url, upload: (u32, u32)) -> Option<(u32, u32)> {
    let (width, height) = upload;
    let to = width_in_name(url).or_else(|| {
        let scaled = url.path().contains("/iht/720p/") && width <= height;
        scaled.then_some(720)
    })?;
    if to == 0 || to > width {
        return None;
    }
    let area = u64::from(height) * u64::from(to);
    let scaled = area / u64::from(width);
    let exact = area.is_multiple_of(u64::from(width)) && scaled.is_multiple_of(2);
    exact.then_some((to, u32::try_from(scaled).ok()?))
}

/// The number in `<name>_<number>w.<ext>`.
fn width_in_name(url: &Url) -> Option<u32> {
    let (stem, _) = url.path_segments()?.next_back()?.rsplit_once('.')?;
    let (_, tag) = stem.rsplit_once('_')?;
    tag.strip_suffix('w')?.parse().ok()
}

/// The number of a `V_EXP<n>` encoding.
fn encoding(key: &str) -> Option<u32> {
    key.strip_prefix("V_EXP")?.parse().ok()
}

fn is_stream(key: &str, url: &Url) -> bool {
    key.contains("HLS") || matches!(ext_from_url(url).as_deref(), Some("m3u8" | "mpd"))
}

/// The biggest of a set of copies of one picture.
fn largest_picture(images: &Value) -> Option<Url> {
    images
        .as_object()?
        .values()
        .filter_map(|i| {
            let area = i["width"].as_u64()?.saturating_mul(i["height"].as_u64()?);
            Some((area, link(&i["url"])?))
        })
        .max_by_key(|(area, url)| (*area, url.path().starts_with("/originals/")))
        .map(|(_, url)| url)
}

/// The player of another site, for a pin that only shows it.
fn other_sites_player(pin: &Value) -> Option<Url> {
    // GIF pins name their own file here.
    link(&pin["embed"]["src"])
        .filter(|url| !host_matches(url, "pinimg.com") && !url.host_str().is_some_and(is_pinterest))
}

fn title(pin: &Value) -> Option<String> {
    ["title", "grid_title", "description"]
        .iter()
        .find_map(|k| text(&pin[*k]))
        .and_then(|t| title_from_text(&t, TITLE_CHARS))
        .or_else(|| Some(format!("{} on Pinterest", uploader(pin)?.name)))
}

fn uploader(pin: &Value) -> Option<Author> {
    let pinner = &pin["pinner"];
    let username = text(&pinner["username"]);
    Some(Author {
        name: text(&pinner["full_name"]).or_else(|| username.clone())?,
        url: username
            .as_deref()
            .and_then(|u| Url::parse(&format!("https://www.pinterest.com/{u}/")).ok()),
        id: username,
    })
}

/// One video of the pin with the id `pin_id`.
fn media(pin: &Value, pin_id: &str, title: String, page: Url, video: Video) -> MediaInfo {
    let hash = video.formats.iter().filter_map(|f| hash(&f.url)).min();
    let id = items::id(pin_id, hash, &video.formats);
    let mut info = new_media(ID, id, title, page, video.formats);
    info.description = text(&pin["description"]);
    info.timestamp = pin["created_at"].as_str().and_then(mail_time);
    info.duration_ms = video.duration_ms;
    info.uploader = uploader(pin);
    info.thumbnails = video.thumbnail.map(new_thumbnail).into_iter().collect();
    info
}

/// Unix seconds from a mail-style time: `Thu, 25 Jun 2020 08:27:02 +0000`.
fn mail_time(s: &str) -> Option<i64> {
    let (_, rest) = s.split_once(',')?;
    let [day, month, year, clock, zone] = *rest.split_whitespace().collect::<Vec<_>>() else {
        return None;
    };
    // The site always writes UTC.
    if !matches!(zone, "+0000" | "GMT" | "UTC") {
        return None;
    }
    let day = day.parse().ok()?;
    let month = month_number(month)?;
    let year = year.parse().ok()?;
    let mut clock = clock.splitn(3, ':').map(|n| n.parse().ok());
    let (hour, minute, second) = (clock.next()??, clock.next()??, clock.next()??);
    unix_time((year, month, day), (hour, minute, second))
}

fn size(v: &Value) -> Option<u32> {
    small_number(v).filter(|n| *n > 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use allmedia_extract::{Selection, Selector, types::FormatKind};

    fn url(s: &str) -> Url {
        Url::parse(s).expect("url")
    }

    #[test]
    fn links() {
        let pin = |id: &str| Some(Link::Pin(id.into()));
        for (link, want) in [
            (
                "https://www.pinterest.com/pin/1000000000000001/",
                pin("1000000000000001"),
            ),
            (
                "https://pinterest.com/pin/1000000000000001",
                pin("1000000000000001"),
            ),
            (
                "https://co.pinterest.com/pin/1000000000000001/",
                pin("1000000000000001"),
            ),
            (
                "https://www.pinterest.de/pin/1000000000000001/",
                pin("1000000000000001"),
            ),
            (
                "https://pinterest.co.uk/pin/1000000000000001/",
                pin("1000000000000001"),
            ),
            (
                "https://www.pinterest.com.au/pin/1000000000000001/",
                pin("1000000000000001"),
            ),
            (
                "https://www.pinterest.com/pin/a-walk-by-the-sea--1000000000000001/",
                pin("1000000000000001"),
            ),
            (
                "https://www.pinterest.com/pin/1000000000000001/sent/?invite_code=abc",
                pin("1000000000000001"),
            ),
            (
                "https://www.pinterest.com/pin/e1_AbC-d--9_x/",
                Some(Link::Veiled),
            ),
            ("https://pin.it/4AbCdEfGh", Some(Link::Short)),
            ("https://pin.it/", None),
            ("https://pin.it/a/b", None),
            ("https://www.pinterest.com/", None),
            ("https://www.pinterest.com/sample/", Some(Link::Profile)),
            ("https://pinterest.de/Sample_1", Some(Link::Profile)),
            (
                "https://br.pinterest.com/sample/_saved/",
                Some(Link::Profile),
            ),
            (
                "https://www.pinterest.com/sample/pins/",
                Some(Link::Profile),
            ),
            (
                "https://www.pinterest.com/sample/a-board/",
                Some(Link::Board),
            ),
            (
                "https://www.pinterest.co.uk/sample/a-board/a-section/",
                Some(Link::Board),
            ),
            ("https://www.pinterest.com/sample/a/b/c/", None),
            ("https://help.pinterest.com/sample/", None),
            ("https://business.pinterest.com/insights/", None),
            ("https://www.pinterest.com/ideas/", Some(Link::Ideas)),
            (
                "https://de.pinterest.com/ideas/art/961238559656/?x=1",
                Some(Link::Ideas),
            ),
            ("https://www.pinterest.com/today/", Some(Link::Ideas)),
            ("https://help.pinterest.com/ideas/", None),
            ("https://www.pinterest.com/robots.txt", None),
            ("https://www.pinterest.com/ab/", None),
            ("https://www.pinterest.com/search/pins/?q=sea", None),
            ("https://www.pinterest.com/pin/create/button/", None),
            ("https://pinterest.com.example/pin/1/", None),
            ("https://pinterest.com.evil.io/pin/1/", None),
            ("https://notpinterest.com/pin/1/", None),
            ("https://my-pinterest.com/pin/1/", None),
            ("https://pinterest.example.com/pin/1/", None),
            ("https://notpin.it/4AbCdEfGh", None),
            ("ftp://www.pinterest.com/pin/1/", None),
        ] {
            assert_eq!(classify(&url(link)), want, "{link}");
        }
    }

    const VIDEO: &str = include_str!("../tests/fixtures/pinterest-video.json");
    const SCALED: &str = include_str!("../tests/fixtures/pinterest-video-scaled.json");
    const SCALED_FOLDER: &str =
        include_str!("../tests/fixtures/pinterest-video-scaled-folder.json");
    const STORY: &str = include_str!("../tests/fixtures/pinterest-story.json");
    const CAROUSEL: &str = include_str!("../tests/fixtures/pinterest-carousel.json");
    const PICTURE: &str = include_str!("../tests/fixtures/pinterest-picture.json");
    const EMBED: &str = include_str!("../tests/fixtures/pinterest-embed.json");
    const GONE: &str = include_str!("../tests/fixtures/pinterest-not-found.json");
    const PIN: &str = "1000000000000001";

    fn reply(s: &str) -> Value {
        serde_json::from_str(s).expect("json")
    }

    fn ids(info: &MediaInfo) -> Vec<&str> {
        info.formats.iter().map(|f| f.id.as_str()).collect()
    }

    #[test]
    fn short_links_lead_to_pins() {
        let behind = |s: &str| behind_short_link(&url(s));
        assert_eq!(
            behind("https://www.pinterest.com/pin/1000000000000001/sent/?sfo=1").ok(),
            Some(PIN.to_owned())
        );
        assert!(matches!(
            behind("https://www.pinterest.com/"),
            Err(ExtractError::NotFound)
        ));
        for (link, want) in [
            ("https://www.pinterest.com/sample/a-board/", "boards"),
            ("https://www.pinterest.com/sample/", "Pinterest profiles"),
            ("https://www.pinterest.com/ideas/", "Pinterest ideas"),
            ("https://www.pinterest.com/search/", "boards and profiles"),
        ] {
            assert!(matches!(
                behind(link),
                Err(ExtractError::NotSupported(what)) if what.contains(want)
            ));
        }
        assert!(matches!(
            behind("https://www.pinterest.com/pin/e1_AbC/"),
            Err(ExtractError::NotSupported(what)) if what.contains("e1_")
        ));
    }

    #[test]
    fn reads_a_video_pin() {
        let Ok(Extraction::Media(info)) = from_reply(&reply(VIDEO), PIN) else {
            panic!("expected media");
        };
        assert_eq!(info.id, "1000000000000001-aa0001");
        assert_eq!(info.title, "Paper boat");
        assert_eq!(
            info.webpage_url.as_str(),
            "https://www.pinterest.com/pin/1000000000000001/"
        );
        assert_eq!(
            info.description.as_deref(),
            Some("How to fold a paper boat.")
        );
        assert_eq!(info.duration_ms, Some(57_700));
        assert_eq!(info.timestamp, Some(1_593_073_622));
        let uploader = info.uploader.as_ref().expect("uploader");
        assert_eq!(uploader.name, "Sample Pinner");
        assert_eq!(uploader.id.as_deref(), Some("samplepinner"));
        assert_eq!(info.thumbnails.len(), 1);

        // Both HLS variants are the same stream, so it is listed once.
        assert_eq!(ids(&info), ["v_hlsv4", "v_720p"]);
        assert_eq!(info.formats[0].protocol, Protocol::Hls);
        assert_eq!(info.formats[0].kind, FormatKind::Muxed);
        let file = &info.formats[1];
        assert_eq!(file.protocol, Protocol::Http);
        assert_eq!(file.kind, FormatKind::Muxed);
        assert_eq!(file.ext, "mp4");
        // The site states 1080 by 1920, which this kind of file may not be.
        assert_eq!((file.width, file.height), (None, None));
    }

    #[test]
    fn scaled_files_are_listed_in_their_own_size() {
        // The site states 1080 by 1920 for every entry of both. The files'
        // own headers say 720 by 1280.
        for fixture in [SCALED, SCALED_FOLDER] {
            let Ok(Extraction::Media(info)) = from_reply(&reply(fixture), PIN) else {
                panic!("expected media");
            };
            assert_eq!(ids(&info), ["v_hlsv4", "v_720p"]);
            let file = &info.formats[1];
            assert_eq!((file.width, file.height), (Some(720), Some(1280)));
        }
    }

    /// Uploads, addresses, and what the files' headers said on the live site.
    #[test]
    fn sizes_from_addresses() {
        let size = |path: &str, upload| {
            let url = url(&format!("https://v1.pinimg.com/videos/{path}"));
            file_size(&url, upload)
        };
        let named = "iht/expMp4/aa/00/02/aa0002_720w.mp4";
        assert_eq!(size(named, (1080, 1920)), Some((720, 1280)));
        assert_eq!(size(named, (1000, 1500)), Some((720, 1080)));
        assert_eq!(size(named, (1080, 1080)), Some((720, 720)));
        assert_eq!(size(named, (720, 1280)), Some((720, 1280)));
        assert_eq!(size(named, (1080, 720)), Some((720, 480)));
        let small = "iht/expMp4/aa/00/02/aa0002_540w.mp4";
        assert_eq!(size(small, (540, 960)), Some((540, 960)));
        // These were 736 by 414 (twice) and 598 by 1066.
        assert_eq!(size(named, (1920, 1080)), None);
        assert_eq!(size(named, (1280, 720)), None);
        assert_eq!(size(named, (606, 1080)), None);

        let folder = "iht/720p/aa/00/03/aa0003.mp4";
        assert_eq!(size(folder, (1080, 1920)), Some((720, 1280)));
        assert_eq!(size(folder, (1000, 1500)), Some((720, 1080)));
        // Not seen, so not claimed.
        assert_eq!(size(folder, (1080, 720)), None);

        // 1080 by 1920 came as itself and as 720 by 1280, and 1280 by 674 as
        // 227 by 120.
        let other = "mc/720p/aa/00/01/aa0001.mp4";
        assert_eq!(size(other, (1080, 1920)), None);
        assert_eq!(size(other, (1280, 674)), None);
    }

    #[test]
    fn odd_file_names_have_no_size() {
        for name in [
            "a_t4.mp4",
            "a_w.mp4",
            "a_0w.mp4",
            "a_1081w.mp4",
            "a_9999999999w.mp4",
            "_é.mp4",
            "",
        ] {
            let url = url(&format!("https://v1.pinimg.com/videos/{name}"));
            assert_eq!(file_size(&url, (1080, 1920)), None, "{name}");
        }
        let widest = url("https://v1.pinimg.com/a_4294967295w.mp4");
        assert_eq!(
            file_size(&widest, (u32::MAX, u32::MAX - 1)),
            Some((u32::MAX, u32::MAX - 1))
        );
    }

    #[test]
    fn the_newest_stream_comes_first() {
        let list = |newest: &str| {
            json!({
                "V_720P": { "url": "https://v1.pinimg.com/a.mp4" },
                "V_HLSV3_MOBILE": { "url": "https://v1.pinimg.com/a.m3u8" },
                "V_HLSV4": { "url": newest },
            })
        };
        let ids = |list: &Value| {
            let video = video(list).expect("video");
            let ids = video.formats.into_iter().map(|f| f.id);
            ids.collect::<Vec<_>>().join(" ")
        };
        assert_eq!(
            ids(&list("https://v1.pinimg.com/b.m3u8")),
            "v_hlsv4 v_hlsv3_mobile v_720p"
        );
        assert_eq!(ids(&list("https://v1.pinimg.com/a.m3u8")), "v_hlsv4 v_720p");
    }

    #[test]
    fn encodings_are_ordered_by_number() {
        let entry = |name: &str| {
            json!({
                "url": format!("https://v1.pinimg.com/{name}.mp4"),
                "width": 640,
                "height": 1138,
            })
        };
        let list = json!({
            "V_720P": entry("full"),
            "V_EXP10": entry("t10"),
            "V_EXP3": entry("t3"),
            "V_EXP9": entry("t9"),
        });
        let video = video(&list).expect("video");
        let ids: Vec<&str> = video.formats.iter().map(|f| f.id.as_str()).collect();
        assert_eq!(ids, ["v_exp3", "v_exp9", "v_exp10", "v_720p"]);
    }

    #[test]
    fn a_story_with_several_pages_is_a_playlist() {
        let mut story = reply(STORY);
        let Ok(Extraction::Playlist(list)) = from_reply(&story, PIN) else {
            panic!("expected a playlist");
        };
        assert_eq!(list.title.as_deref(), Some("Paper boat"));
        let [
            PlaylistEntry::Media(first),
            PlaylistEntry::Url { url: picture, .. },
            PlaylistEntry::Media(last),
        ] = list.entries.as_slice()
        else {
            panic!("{:?}", list.entries);
        };
        assert_eq!(first.id, "1000000000000001-cc0003");
        assert_eq!(first.title, "Paper boat (1)");
        assert_eq!(ids(first), ["v_hlsv3_mobile", "v_exp3", "v_exp5", "v_exp7"]);
        assert!(
            first
                .formats
                .iter()
                .all(|f| (f.width, f.height) == (None, None))
        );
        let selector = Selector::parse("b").expect("selector");
        assert!(matches!(
            selector.select(&first.formats, first.duration_ms),
            Some(Selection::Single(f)) if f.id == "v_exp7"
        ));
        assert!(picture.path().starts_with("/originals/"), "{picture}");
        assert_eq!(last.id, "1000000000000001-ee0005");
        let first_id = first.id.clone();

        // One page is just a video.
        if let Some(pages) =
            story["resource_response"]["data"]["story_pin_data"]["pages"].as_array_mut()
        {
            pages.truncate(1);
        }
        let Ok(Extraction::Media(info)) = from_reply(&story, PIN) else {
            panic!("expected media");
        };
        assert_eq!(info.id, first_id);
        assert_eq!(info.duration_ms, Some(14_900));
    }

    #[test]
    fn a_carousel_is_a_playlist() {
        let Ok(Extraction::Playlist(list)) = from_reply(&reply(CAROUSEL), PIN) else {
            panic!("expected a playlist");
        };
        assert!(matches!(
            list.entries.as_slice(),
            [PlaylistEntry::Media(v), PlaylistEntry::Url { url, .. }]
                if v.formats.len() == 1 && url.path().starts_with("/736x/")
        ));
    }

    #[test]
    fn a_video_keeps_its_id_when_others_come_and_go() {
        /// The ids by the first links of the videos.
        fn read(pin: &Value) -> Vec<(String, String)> {
            let entries = match from_reply(pin, PIN).expect("pin") {
                Extraction::Media(only) => vec![PlaylistEntry::Media(only)],
                Extraction::Playlist(list) => list.entries,
                other => panic!("{other:?}"),
            };
            let videos = entries.into_iter().map(|entry| match entry {
                PlaylistEntry::Media(info) => (info.formats[0].url.path().to_owned(), info.id),
                other => panic!("{other:?}"),
            });
            videos.collect()
        }
        // A video in some of its addresses, and one that is filed otherwise.
        let filed = |n: u32| {
            let file = |kind: &str, tail: &str| {
                format!("https://v1.pinimg.com/videos/{kind}/ab/cd/{n}/abcd{n}ef{tail}")
            };
            json!({
                "V_HLSV4": { "url": file("iht/hls", ".m3u8") },
                "V_720P": { "url": file("iht/expMp4", "_720w.mp4") },
            })
        };
        let odd =
            |n: u32| json!({ "V_720P": { "url": format!("https://v1.pinimg.com/{n}/v.mp4") } });
        for list in [&filed as &dyn Fn(u32) -> Value, &odd] {
            let carousel = |numbers: &[u32]| {
                let mut pin = reply(CAROUSEL);
                let slots = numbers
                    .iter()
                    .map(|n| json!({ "videos": { "video_list": list(*n) } }));
                pin["resource_response"]["data"]["carousel_data"]["carousel_slots"] =
                    slots.collect();
                read(&pin)
            };
            let story = |numbers: &[u32]| {
                let mut pin = reply(STORY);
                let block = |n: &u32| json!({ "video": { "video_list": list(*n) } });
                let pages = numbers.iter().map(|n| json!({ "blocks": [block(n)] }));
                pin["resource_response"]["data"]["story_pin_data"]["pages"] = pages.collect();
                read(&pin)
            };
            for read in [&carousel as &dyn Fn(&[u32]) -> _, &story] {
                let before = read(&[11, 12, 13, 14]);
                // One is new in front, and one is gone.
                let after = read(&[10, 11, 13, 14]);
                assert_eq!(after[1..], [&before[..1], &before[2..]].concat());
                assert!(before.iter().all(|(_, id)| *id != after[0].1));
                // Also the last one that is left.
                assert_eq!(read(&[13]), before[2..3]);
                for read in [before, after] {
                    let ids: std::collections::HashSet<_> = read.iter().map(|(_, id)| id).collect();
                    assert_eq!(ids.len(), 4, "{read:?}");
                }
            }
        }
    }

    #[test]
    fn hashes_in_addresses() {
        for (path, want) in [
            ("videos/mc/720p/0a/1b/2c/0a1b2c3d.mp4", Some("0a1b2c3d")),
            (
                "videos/iht/expMp4/0a/1b/2c/0a1b2c3d_720w.mp4",
                Some("0a1b2c3d"),
            ),
            (
                "videos/iht/hls/0a/1b/2c/0a1b2c3d_240w.m3u8",
                Some("0a1b2c3d"),
            ),
            // Called like all the others.
            ("videos/0a/1b/2c/0a1b2c3d/index.m3u8", None),
            ("videos/a/b/video.mp4", None),
            ("///x.mp4", None),
            ("a.mp4", None),
            ("", None),
        ] {
            let url = url(&format!("https://v1.pinimg.com/{path}"));
            assert_eq!(hash(&url), want, "{path}");
        }
    }

    #[test]
    fn a_picture_is_a_file() {
        let mut picture = reply(PICTURE);
        let Ok(Extraction::File(file)) = from_reply(&picture, PIN) else {
            panic!("expected a file");
        };
        assert_eq!(file.name, "Paper boat.png");
        assert!(file.url.path().starts_with("/originals/"), "{}", file.url);

        // Without words the pin is named after who pinned it.
        for field in ["title", "grid_title", "description"] {
            picture["resource_response"]["data"][field] = " ".into();
        }
        let Ok(Extraction::File(file)) = from_reply(&picture, PIN) else {
            panic!("expected a file");
        };
        assert_eq!(file.name, "Sample Pinner on Pinterest.png");

        for (title, name) in [("A boat, of paper.", "A boat, of paper"), ("...", PIN)] {
            picture["resource_response"]["data"]["title"] = title.into();
            let Ok(Extraction::File(file)) = from_reply(&picture, PIN) else {
                panic!("expected a file");
            };
            assert_eq!(file.name, format!("{name}.png"));
        }
    }

    #[test]
    fn another_sites_player_is_handed_over() {
        let mut pin = reply(EMBED);
        assert!(matches!(
            from_reply(&pin, PIN),
            Ok(Extraction::Redirect(to)) if to.host_str() == Some("player.video.example")
        ));
        // A GIF pin names its own file there.
        pin["resource_response"]["data"]["embed"]["src"] =
            "https://i.pinimg.com/originals/aa/00/01/aa0001.gif".into();
        assert!(matches!(from_reply(&pin, PIN), Ok(Extraction::File(_))));
    }

    #[test]
    fn failures() {
        assert!(matches!(
            from_reply(&reply(GONE), PIN),
            Err(ExtractError::NotFound)
        ));
        let mut refused = reply(GONE);
        let mut with = |status: u16| {
            refused["resource_response"]["error"]["http_status"] = status.into();
            from_reply(&refused, PIN).expect_err("refused")
        };
        assert!(matches!(with(401), ExtractError::LoginRequired));
        assert!(matches!(with(403), ExtractError::Refused(_)));
        assert!(matches!(with(429), ExtractError::RateLimited));
        assert!(matches!(with(500), ExtractError::Parse { .. }));

        let err = from_reply(&reply("{}"), PIN).expect_err("unknown shape");
        assert!(err.to_string().contains("may need an update"), "{err}");

        let mut empty = reply(PICTURE);
        empty["resource_response"]["data"]["images"] = Value::Null;
        assert!(matches!(
            from_reply(&empty, PIN),
            Err(ExtractError::NoMedia(_))
        ));
    }

    #[test]
    fn times() {
        for (s, want) in [
            ("Thu, 01 Jan 1970 00:00:00 +0000", Some(0)),
            ("Thu, 29 Feb 2024 12:00:00 +0000", Some(1_709_208_000)),
            ("Thu, 29 Feb 2024 12:00:00 +0100", None),
            ("Thu, 29 Foo 2024 12:00:00 +0000", None),
            ("2024-02-29T12:00:00Z", None),
        ] {
            assert_eq!(mail_time(s), want, "{s}");
        }
    }
}
