//! Public Instagram posts and reels. See `docs/extractors/instagram.md`.

use allmedia_extract::{
    BoxFuture, ExtractCx, ExtractError, Extraction, Extractor, PatchSet, Url, html,
    manifest::no_sound,
    types::{Author, FileInfo, Format, FormatKind, MediaInfo, Playlist, PlaylistEntry, Thumbnail},
    util::{
        TITLE_CHARS, ext_from_mime, ext_from_url, from_base64, link, new_format, new_media,
        new_thumbnail, number, parse_iso_duration, query_value, scaled_side, small_number, text,
        title_from_text,
    },
};
use serde_json::Value;

use crate::{items, names::instagram as name};

const ID: &str = "instagram";

/// Where posts live for people, whatever address the requests go to.
const SITE: &str = "https://www.instagram.com";

// Defaults for the values kept in the [`PatchSet`].

/// The post in the page's data, and inside it what a visitor who is not
/// signed in may see.
const MEDIA_KEY: &str = "xig_polaris_media";
const SHOWN_KEY: &str = "if_not_gated_logged_out";
/// Where a video link says which encoding its file is: a query parameter
/// holding base64 JSON, and the key of the encoding's tag in it.
const ENCODING_PARAM: &str = "efg";
const ENCODING_KEY: &str = "vencode_tag";
/// How the page names the view it shows when there is no such post.
const MISSING_MARKER: &str = r#""tracePolicy":"polaris.httpErrorPage""#;
const REFERER: &str = "https://www.instagram.com/";
const API_BASE: &str = "https://www.instagram.com";
const POST_PATH: &str = "/p/{shortcode}/";
/// The site serves the post to browsers, so the request looks like one's.
const USER_AGENT: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 \
    (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";
/// The page request says it is a person opening a link. Without this the
/// site answers with its "not available" view and no post in the page.
const FETCH_MODE_HEADER: &str = "Sec-Fetch-Mode";
const FETCH_MODE: &str = "navigate";

/// The most that is read of a post's DASH manifest. The ones seen are 3 to
/// 15 kB with up to six encodings.
const MANIFEST_BYTES: usize = 1 << 20;
const MANIFEST_ENCODINGS: usize = 64;

/// What [`ExtractError::NotSupported`] calls the page of an account.
const PROFILES: &str = "Instagram profiles";

/// Public Instagram posts and reels.
#[derive(Debug, Clone, Copy, Default)]
pub struct Instagram;

/// What an Instagram link points at.
#[derive(Debug, PartialEq, Eq)]
enum Link {
    /// A post, reel or video, by its shortcode.
    Post(String),
    /// A share link. The site redirects it to the post.
    Share,
    /// A story or a highlight. The site shows these to signed-in people only.
    Story,
    /// The page of an account, or one of its tabs.
    Profile,
}

/// The kinds of post page: `/p/<code>/`, `/reel/<code>/` and so on.
const POST_KINDS: &[&str] = &["p", "reel", "reels", "tv"];

/// First path segments that are never a user name: pages of the site, and the
/// files at its root (a user name may hold a dot too).
const NOT_USERS: &[&str] = &[
    "share",
    "stories",
    "explore",
    "accounts",
    "api",
    "s",
    "p",
    "reel",
    "reels",
    "tv",
    "about",
    "ajax",
    "challenge",
    "client_error",
    "developer",
    "direct",
    "directory",
    "favicon.ico",
    "graphql",
    "legal",
    "logging",
    "oauth",
    "publicapi",
    "qp",
    "query",
    "robots.txt",
    "web",
];

fn classify(url: &Url) -> Option<Link> {
    if !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    let host = url.host_str()?.trim_end_matches('.').to_ascii_lowercase();
    let sub = host
        .strip_suffix("instagram.com")
        .or_else(|| host.strip_suffix("instagr.am"))?;
    // Other subdomains (help, about, business) are different sites.
    if !matches!(sub, "" | "www." | "m.") {
        return None;
    }
    classify_path(url)
}

/// [`classify`] without the look at the host. Also used on the address a
/// share link leads to.
fn classify_path(url: &Url) -> Option<Link> {
    let parts: Vec<&str> = url.path_segments()?.filter(|s| !s.is_empty()).collect();
    match parts.as_slice() {
        ["stories", _, ..] | ["s", _, ..] => Some(Link::Story),
        ["share", _] | ["share", _, _] => Some(Link::Share),
        [kind, code, ..] if POST_KINDS.contains(kind) => shortcode(kind, code),
        [user, kind, code, ..] if POST_KINDS.contains(kind) && is_user(user) => {
            shortcode(kind, code)
        }
        [user] | [user, "reels" | "tagged" | "channel"] if is_user(user) => Some(Link::Profile),
        _ => None,
    }
}

fn shortcode(kind: &str, code: &str) -> Option<Link> {
    // `/reels/audio/<id>/` is the page of a sound, not a post.
    let sound_page = kind == "reels" && code == "audio";
    let valid = code
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'));
    (valid && !sound_page).then(|| Link::Post(code.to_owned()))
}

fn is_user(name: &str) -> bool {
    !NOT_USERS.contains(&name)
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_'))
}

impl Extractor for Instagram {
    fn id(&self) -> &'static str {
        ID
    }

    fn matches(&self, url: &Url) -> bool {
        classify(url).is_some()
    }

    fn refuses(&self, url: &Url) -> bool {
        matches!(classify(url), Some(Link::Story | Link::Profile))
    }

    fn extract<'a>(
        &'a self,
        cx: &'a ExtractCx,
        url: &'a Url,
    ) -> BoxFuture<'a, Result<Extraction, ExtractError>> {
        Box::pin(async move {
            let patches = cx.patches();
            let (code, page) = match classify(url) {
                Some(Link::Post(code)) => {
                    let path = patches
                        .str(ID, name::post_path, POST_PATH)
                        .replace("{shortcode}", &code);
                    let page = fetch_page(cx, &api_url(patches, &path)?).await?;
                    (code, page)
                }
                Some(Link::Share) => {
                    // The site answers a share link with a redirect to the
                    // post, so the page that arrives is the post's own.
                    let page = fetch_page(cx, &api_url(patches, url.path())?).await?;
                    match classify_path(&page.url) {
                        Some(Link::Post(code)) => (code, page),
                        Some(Link::Story) => return Err(ExtractError::LoginRequired),
                        Some(Link::Profile) => return Err(ExtractError::NotSupported(PROFILES)),
                        _ => return Err(ExtractError::Unsupported(page.url)),
                    }
                }
                Some(Link::Story) => return Err(ExtractError::LoginRequired),
                Some(Link::Profile) => return Err(ExtractError::NotSupported(PROFILES)),
                None => return Err(ExtractError::Unsupported(url.clone())),
            };
            from_page(&page.body, &code, patches)
        })
    }
}

/// A fetched page.
struct Page {
    /// Where the request ended up after redirects.
    url: Url,
    body: String,
}

async fn fetch_page(cx: &ExtractCx, url: &Url) -> Result<Page, ExtractError> {
    let patches = cx.patches();
    let headers = [
        ("User-Agent", patches.str(ID, name::user_agent, USER_AGENT)),
        ("Accept", "text/html,application/xhtml+xml;q=0.9,*/*;q=0.8"),
        ("Accept-Language", "en-US,en;q=0.9"),
        (
            patches.str(ID, name::fetch_mode_header, FETCH_MODE_HEADER),
            patches.str(ID, name::fetch_mode, FETCH_MODE),
        ),
    ];
    let response = cx.get(url, &headers).await.map_err(by_status)?;
    let (url, body) = cx.read_text(response).await?;
    // Whatever was asked for, a visitor the site wants signed in ends up
    // on the sign-in page. Nothing on it belongs to the post.
    if is_login_page(&url) {
        return Err(ExtractError::LoginRequired);
    }
    Ok(Page { url, body })
}

/// Reads a fetched post page. No I/O. The page is the only request: what
/// it says is final, and nothing else is asked after it.
fn from_page(page: &str, asked: &str, patches: &PatchSet) -> Result<Extraction, ExtractError> {
    if let Some(media) = page_media(page, patches) {
        return from_json(&media, asked, patches);
    }
    if is_missing_view(page, patches) {
        return Err(ExtractError::NotFound);
    }
    Err(ExtractError::parse(ID, "no post in the post page"))
}

/// The post as the post page carries it: the value under the media key, in
/// whichever of the page's JSON blocks holds it.
fn page_media(page: &str, patches: &PatchSet) -> Option<Value> {
    let key = patches.str(ID, name::media_key, MEDIA_KEY);
    html::scripts(page, "application/json")
        .iter()
        // The page has dozens of these blocks; one names the post.
        .filter(|block| block.contains(key))
        .filter_map(|block| serde_json::from_str::<Value>(block).ok())
        .find_map(|json| find_key(json, key))
}

/// The first value kept under `key`, however deep it sits. The blocks wrap
/// their data in layers that are the web app's business and change freely.
fn find_key(json: Value, key: &str) -> Option<Value> {
    match json {
        Value::Object(mut map) => match map.remove(key) {
            Some(found) => Some(found),
            None => map.into_iter().find_map(|(_, inner)| find_key(inner, key)),
        },
        Value::Array(items) => items.into_iter().find_map(|inner| find_key(inner, key)),
        _ => None,
    }
}

/// Whether the page is the site's "Sorry, this page isn't available" view.
/// It comes with HTTP 200 for a post that does not exist, and names no
/// post at all.
fn is_missing_view(page: &str, patches: &PatchSet) -> bool {
    let marker = patches.str(ID, name::missing_marker, MISSING_MARKER);
    !marker.is_empty() && page.contains(marker)
}

/// Reads the post the page carries (see [`page_media`]). No I/O. `asked` is
/// the shortcode of the link.
fn from_json(media: &Value, asked: &str, patches: &PatchSet) -> Result<Extraction, ExtractError> {
    let node = match media.get(patches.str(ID, name::shown_key, SHOWN_KEY)) {
        Some(node) if node.is_object() => node,
        // The site knows the post and holds it back from a visitor who is
        // not signed in: it names the post and leaves out what it shows.
        Some(Value::Null) => return Err(ExtractError::LoginRequired),
        None if media.is_null() => return Err(ExtractError::LoginRequired),
        _ => return Err(ExtractError::parse(ID, "no post in the page's data")),
    };
    let post = Post::new(node, asked, patches);

    if let Some(slides) = node["carousel_media"].as_array().filter(|s| !s.is_empty()) {
        return post.carousel(slides).map(Extraction::Playlist);
    }

    if let Some(info) = post.video(node, post.title.clone(), post.page.clone()) {
        return Ok(Extraction::Media(Box::new(info)));
    }
    if let Some(picture) = picture(node) {
        return Ok(Extraction::File(Box::new(post.file(picture))));
    }
    Err(ExtractError::NoMedia(post.page))
}

/// What every item of a post shares: the caption and the date of a
/// carousel's slides are empty, and the account is the post's.
struct Post<'a> {
    node: &'a Value,
    code: String,
    title: String,
    caption: Option<String>,
    /// The post's page on the site.
    page: Url,
    patches: &'a PatchSet,
}

impl<'a> Post<'a> {
    fn new(node: &'a Value, asked: &str, patches: &'a PatchSet) -> Self {
        let code = text(&node["code"]).unwrap_or_else(|| asked.to_owned());
        let caption = text(&node["caption"]["text"]);
        let title = caption
            .as_deref()
            .and_then(|c| title_from_text(c, TITLE_CHARS))
            .or_else(|| text(&node["user"]["username"]).map(|u| format!("{u} on Instagram")))
            .unwrap_or_else(|| format!("Instagram post {code}"));
        // Reels have their own address; everything else is a plain post.
        let kind = match node["product_type"].as_str() {
            Some("clips") => "reel",
            _ => "p",
        };
        let page = page_url(kind, &code);
        Self {
            node,
            code,
            title,
            caption,
            page,
            patches,
        }
    }

    /// What a request for one of the post's files says it comes from.
    fn referer(&self) -> String {
        self.patches.str(ID, name::referer, REFERER).to_owned()
    }

    /// The video in `item` (the post itself or one slide), if it is one.
    fn video(&self, item: &Value, title: String, page: Url) -> Option<MediaInfo> {
        let formats = self.formats(item);
        if formats.is_empty() {
            return None;
        }
        let mut info = new_media(ID, &self.code, title, page, formats);
        info.description = self.caption.clone();
        info.timestamp = number(&self.node["taken_at"]).and_then(|t| i64::try_from(t).ok());
        info.duration_ms = manifest_duration(&item["video_dash_manifest"]);
        info.uploader = self.owner();
        info.thumbnails = covers(item);
        info.http_headers.insert("Referer".into(), self.referer());
        Some(info)
    }

    /// The formats of the video in `item`, worst to best: its progressive
    /// files, and the encodings of the DASH manifest the page carries with
    /// it. Each of those is a whole file behind a link of its own, holding
    /// the picture or the sound. The largest are often only there.
    fn formats(&self, item: &Value) -> Vec<Format> {
        // The site lists "versions" by a type number (101 to 103). Every
        // post seen on 2026-12-25 had one link under all three, so a link
        // is kept once, under the first type that names it.
        let mut files: Vec<(Option<u64>, Url)> = Vec::new();
        for version in item["video_versions"].as_array().into_iter().flatten() {
            let kind = number(&version["type"]);
            let Some(url) = link(&version["url"]) else {
                continue;
            };
            // A type is a format's id below, so it is kept once as well.
            if !files.iter().any(|(k, u)| *k == kind || *u == url) {
                files.push((kind, url));
            }
        }

        // Said of the whole video. Its direct file is then a picture without
        // sound like the encodings, and no better than a larger one of them.
        let kind = if item["has_audio"] == false {
            FormatKind::VideoOnly
        } else {
            FormatKind::Muxed
        };
        let alone = files.len() == 1;
        let size = |name: &str| small_number(&item[name]);
        let post = size("original_width").zip(size("original_height"));
        let mut formats: Vec<Format> = files
            .into_iter()
            .map(|(number, url)| {
                let id = match number {
                    _ if alone => "video".to_owned(),
                    Some(number) => format!("video-{number}"),
                    None => "video-0".to_owned(),
                };
                let (width, height) = post.map(|post| file_size(&url, post, self.patches)).unzip();
                Format {
                    kind,
                    width,
                    height,
                    note: no_sound(kind),
                    ..new_format(id, url, "mp4")
                }
            })
            .collect();
        let manifest = item["video_dash_manifest"].as_str().unwrap_or_default();
        // Never matched with the direct files, though the links often share a
        // path: the query decides which file is served, and the two differ in
        // size and tracks. So the manifest's figures say nothing about a
        // direct file.
        formats.extend(manifest_encodings(manifest));
        // By frame size (sound has none), then by bitrate. Stable: the rest
        // stays in the site's order.
        formats.sort_by_key(|f| {
            let area = u64::from(f.width.unwrap_or(0)) * u64::from(f.height.unwrap_or(0));
            (area, f.tbr_kbps)
        });
        formats
    }

    /// A post with several slides, in the post's order. Videos come with
    /// everything known about them; pictures are plain links to fetch.
    fn carousel(&self, slides: &[Value]) -> Result<Playlist, ExtractError> {
        let mut entries = Vec::new();
        for (slide, n) in slides.iter().zip(1..) {
            // The number is the slide's place in the post, pictures counted.
            let title = format!("{} ({n})", self.title);
            if let Some(mut info) = self.video(slide, title, self.slide_page(n)) {
                info.id = items::id(&self.code, slide_id(slide).as_deref(), &info.formats);
                entries.push(PlaylistEntry::Media(Box::new(info)));
            } else if let Some(url) = picture(slide) {
                entries.push(PlaylistEntry::link(url));
            }
        }
        if entries.is_empty() {
            return Err(ExtractError::NoMedia(self.page.clone()));
        }
        items::tell_apart(&mut entries);
        Ok(Playlist {
            extractor: ID.into(),
            id: self.code.clone(),
            title: Some(self.title.clone()),
            webpage_url: self.page.clone(),
            entries,
            left_out: vec![],
        })
    }

    /// The site's own link to one slide of a post.
    fn slide_page(&self, n: usize) -> Url {
        let mut page = self.page.clone();
        page.query_pairs_mut()
            .append_pair("img_index", &n.to_string());
        page
    }

    /// A post that is one picture: an ordinary file, named after the post.
    fn file(&self, picture: Url) -> FileInfo {
        let name = items::picture_name(&self.title, &self.code, &picture_ext(&picture));
        let mut file = FileInfo::new(ID, name, picture, self.page.clone());
        file.http_headers.insert("Referer".into(), self.referer());
        file
    }

    fn owner(&self) -> Option<Author> {
        let user = &self.node["user"];
        let username = text(&user["username"])?;
        Some(Author {
            name: text(&user["full_name"]).unwrap_or_else(|| username.clone()),
            url: Url::parse(&format!("{SITE}/{username}/")).ok(),
            id: Some(username),
        })
    }
}

/// The site's own id for a slide: its number, or else its shortcode.
fn slide_id(slide: &Value) -> Option<String> {
    text(&slide["pk"]).or_else(|| text(&slide["code"]))
}

/// The picture in `item`. A video has a cover picture in the same places,
/// which is not what was asked for.
fn picture(item: &Value) -> Option<Url> {
    if is_video(item) {
        return None;
    }
    // A picture's candidates come without sizes. The first is the whole
    // picture; the rest, and `display_uri`, are scaled down.
    item["image_versions2"]["candidates"]
        .as_array()
        .into_iter()
        .flatten()
        .find_map(|candidate| link(&candidate["url"]))
        .or_else(|| link(&item["display_uri"]))
}

/// The pixel size of the file behind a video link. `post` is the size the
/// post states, which is the size of what was uploaded. The file is often
/// a smaller encoding, and its link says which one: a tag such as
/// `xpv_progressive.INSTAGRAM.CLIPS.C3.480.dash_baseline_2_v1`, where the
/// number is the shorter side in pixels. Without a readable tag the post's
/// size stands.
fn file_size(url: &Url, post: (u32, u32), patches: &PatchSet) -> (u32, u32) {
    let (width, height) = post;
    let short = width.min(height);
    match encoded_short_side(url, patches) {
        Some(to) if to > 0 && to < short => (
            scaled_side(width, short, to),
            scaled_side(height, short, to),
        ),
        _ => post,
    }
}

/// The number in the encoding tag of a video link.
fn encoded_short_side(url: &Url, patches: &PatchSet) -> Option<u32> {
    let param = patches.str(ID, name::encoding_param, ENCODING_PARAM);
    let packed = query_value(url, param)?;
    // A plus sign in a query string reads back as a space.
    let packed = from_base64(&packed.replace(' ', "+"))?;
    let about: Value = serde_json::from_slice(&packed).ok()?;
    about[patches.str(ID, name::encoding_key, ENCODING_KEY)]
        .as_str()?
        .split('.')
        .find_map(|part| part.parse().ok())
}

/// The cover pictures of a video. Unlike a picture's, their candidates
/// carry sizes; whole frames and square cuts are listed together.
fn covers(item: &Value) -> Vec<Thumbnail> {
    let listed: Vec<Thumbnail> = item["image_versions2"]["candidates"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|candidate| {
            Some(Thumbnail {
                url: link(&candidate["url"])?,
                width: small_number(&candidate["width"]),
                height: small_number(&candidate["height"]),
            })
        })
        .collect();
    if !listed.is_empty() {
        return listed;
    }
    link(&item["display_uri"])
        .map(new_thumbnail)
        .into_iter()
        .collect()
}

/// The length of a video in milliseconds. The post does not state it. The
/// DASH manifest it carries does, as an ISO 8601 duration.
fn manifest_duration(manifest: &Value) -> Option<u64> {
    const ATTRIBUTE: &str = "mediaPresentationDuration=\"";
    let manifest = manifest.as_str()?;
    let rest = &manifest[manifest.find(ATTRIBUTE)? + ATTRIBUTE.len()..];
    parse_iso_duration(&rest[..rest.find('"')?])
}

/// The encodings a post's DASH manifest lists, in its order.
///
/// This reads the few attributes needed and no more XML than the site
/// writes. What it cannot read, a cut-off encoding included, is left out.
fn manifest_encodings(manifest: &str) -> Vec<Format> {
    let mut found: Vec<Format> = Vec::new();
    if manifest.len() > MANIFEST_BYTES {
        return found;
    }
    for set in Elements::of(manifest, "AdaptationSet") {
        // Encrypted media is never offered.
        if set.body.contains("<ContentProtection") {
            continue;
        }
        for encoding in Elements::of(set.body, "Representation") {
            if found.len() == MANIFEST_ENCODINGS {
                return found;
            }
            if let Some(format) = manifest_format(&set, &encoding)
                && !found.iter().any(|f| f.id == format.id)
            {
                found.push(format);
            }
        }
    }
    found
}

/// One `<Representation>` as a format. Its id is the site's own for the
/// file, so it stays the same between readings.
fn manifest_format(set: &Element, encoding: &Element) -> Option<Format> {
    // What all encodings of a set share may be written on the set.
    let field = |name: &str| encoding.attr(name).or_else(|| set.attr(name));
    let whole = |name: &str| field(name)?.parse::<u32>().ok().filter(|n| *n > 0);

    let id = encoding.attr("id").filter(|id| !id.is_empty())?;
    let base = Elements::of(encoding.body, "BaseURL").next()?;
    let url = Url::parse(&html::unescape(base.body.trim())).ok()?;
    if !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    let mime = field("mimeType")?;
    let kind = match mime.split_once('/')?.0 {
        "video" => FormatKind::VideoOnly,
        "audio" => FormatKind::AudioOnly,
        // Captions and thumbnails.
        _ => return None,
    };
    let is_video = kind == FormatKind::VideoOnly;
    let codecs = field("codecs").filter(|c| !c.is_empty());
    let (vcodec, acodec) = if is_video {
        (codecs, None)
    } else {
        (None, codecs)
    };
    Some(Format {
        kind,
        vcodec,
        acodec,
        width: whole("width").filter(|_| is_video),
        height: whole("height").filter(|_| is_video),
        fps: field("frameRate").and_then(|rate| frame_rate(&rate)),
        tbr_kbps: whole("bandwidth").map(|bits| bits / 1000),
        // The site's own addition to the format: the exact size of the file.
        filesize: encoding
            .attr("FBContentLength")
            .and_then(|bytes| bytes.parse().ok()),
        note: no_sound(kind),
        ..new_format(
            format!("dash-{id}"),
            url,
            ext_from_mime(&mime).unwrap_or("mp4"),
        )
    })
}

/// `30`, or a fraction such as `15360/512`.
fn frame_rate(rate: &str) -> Option<f32> {
    let (frames, seconds) = rate.split_once('/').unwrap_or((rate, "1"));
    let fps = frames.parse::<f32>().ok()? / seconds.parse::<f32>().ok()?;
    (fps.is_finite() && fps > 0.0).then_some(fps)
}

/// An XML element: the text of its attributes and what stands inside it.
struct Element<'a> {
    attrs: &'a str,
    body: &'a str,
}

impl Element<'_> {
    /// The value of an attribute, with entities decoded.
    fn attr(&self, name: &str) -> Option<String> {
        let mut rest = self.attrs;
        loop {
            let (key, after) = rest.split_once('=')?;
            let after = after.trim_start();
            let quote = after.chars().next().filter(|c| matches!(c, '"' | '\''))?;
            let (value, after) = after[1..].split_once(quote)?;
            if key.trim() == name {
                return Some(html::unescape(value).into_owned());
            }
            rest = after;
        }
    }
}

/// The elements of one name in a piece of XML, in order. Elements of one
/// name do not nest in a manifest. One without its end stops the search.
struct Elements<'a> {
    rest: &'a str,
    name: &'static str,
}

impl<'a> Elements<'a> {
    fn of(xml: &'a str, name: &'static str) -> Self {
        Self { rest: xml, name }
    }
}

impl<'a> Iterator for Elements<'a> {
    type Item = Element<'a>;

    fn next(&mut self) -> Option<Element<'a>> {
        loop {
            let (_, tag) = self.rest.split_once('<')?;
            self.rest = tag;
            let Some(tag) = tag.strip_prefix(self.name) else {
                continue;
            };
            // Another element whose name only starts the same.
            if !tag.starts_with(|c: char| c.is_ascii_whitespace() || matches!(c, '>' | '/')) {
                continue;
            }
            let (attrs, after) = tag.split_at(tag_end(tag)?);
            let after = &after[1..];
            if let Some(attrs) = attrs.strip_suffix('/') {
                self.rest = after;
                return Some(Element { attrs, body: "" });
            }
            let end = after.find(&format!("</{}>", self.name))?;
            self.rest = &after[end..];
            return Some(Element {
                attrs,
                body: &after[..end],
            });
        }
    }
}

/// Where the `>` that closes a tag is. One inside quotes is text.
fn tag_end(tag: &str) -> Option<usize> {
    let mut quote = None;
    tag.bytes().position(|b| {
        match quote {
            Some(open) if b == open => quote = None,
            Some(_) => {}
            None if matches!(b, b'"' | b'\'') => quote = Some(b),
            None => return b == b'>',
        }
        false
    })
}

/// Whether `item` is a video, with or without a link to fetch.
fn is_video(item: &Value) -> bool {
    item["media_type"] == 2 || item["video_versions"].is_array()
}

/// An address under the base the requests go to.
fn api_url(patches: &PatchSet, path: &str) -> Result<Url, ExtractError> {
    let base = patches
        .str(ID, name::api_base, API_BASE)
        .trim_end_matches('/');
    Url::parse(&format!("{base}{path}"))
        .map_err(|e| ExtractError::parse(ID, format!("address {base}{path}: {e}")))
}

/// The sign-in page, where the site sends visitors it wants to sign in.
fn is_login_page(url: &Url) -> bool {
    url.path().starts_with("/accounts/login")
}

/// Sorts a failed page request by its HTTP status. The body of such an
/// answer cannot be read, so the status is all there is.
fn by_status(err: ExtractError) -> ExtractError {
    match err.http_status() {
        Some(404 | 410) => ExtractError::NotFound,
        // The page is asked for without signing in, so "not authorised"
        // means the site wants a signed-in visitor. Waiting does not help.
        Some(401) => ExtractError::LoginRequired,
        Some(429) => ExtractError::RateLimited,
        Some(403) => {
            ExtractError::Refused("Instagram turned away a request made without signing in".into())
        }
        _ => err,
    }
}

/// The picture's extension from its link. The site serves JPEG unless the
/// link says otherwise.
fn picture_ext(picture: &Url) -> String {
    ext_from_url(picture)
        .filter(|ext| matches!(ext.as_str(), "jpg" | "jpeg" | "png" | "webp" | "heic"))
        .unwrap_or_else(|| "jpg".to_owned())
}

/// The page of a post on the site: `kind` is `p` or `reel`.
fn page_url(kind: &str, code: &str) -> Url {
    Url::parse(&format!("{SITE}/{kind}/{code}/"))
        .or_else(|_| Url::parse(SITE))
        .unwrap_or_else(|_| unreachable!("the site address is a valid link"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use allmedia_extract::{
        DEFAULT_SELECTOR, Selection, Selector,
        types::{FormatKind, Protocol},
    };

    fn url(s: &str) -> Url {
        Url::parse(s).expect("url")
    }

    fn post(code: &str) -> Option<Link> {
        Some(Link::Post(code.to_owned()))
    }

    const VIDEO_PAGE: &str = include_str!("../tests/fixtures/instagram-video.html");
    const REEL_PAGE: &str = include_str!("../tests/fixtures/instagram-reel.html");
    const ENCODINGS_PAGE: &str = include_str!("../tests/fixtures/instagram-encodings.html");
    const SOUND_PAGE: &str = include_str!("../tests/fixtures/instagram-sound.html");
    const PICTURE_PAGE: &str = include_str!("../tests/fixtures/instagram-picture.html");
    const CAROUSEL_PAGE: &str = include_str!("../tests/fixtures/instagram-carousel.html");
    const GATED_PAGE: &str = include_str!("../tests/fixtures/instagram-gated.html");
    const MISSING_PAGE: &str = include_str!("../tests/fixtures/instagram-missing.html");

    /// Reads a page fixture the way `extract` reads a fetched page.
    fn read(page: &str, asked: &str) -> Result<Extraction, ExtractError> {
        from_page(page, asked, &PatchSet::new())
    }

    #[test]
    fn links() {
        for (link, want) in [
            (
                "https://www.instagram.com/p/CxAmPlE0001/",
                post("CxAmPlE0001"),
            ),
            ("https://instagram.com/p/CxAmPlE0001", post("CxAmPlE0001")),
            (
                "http://instagram.com/p/CxAmPlE0001/?utm_source=ig_web_copy_link&img_index=2",
                post("CxAmPlE0001"),
            ),
            (
                "https://www.instagram.com/reel/CxAmPlE0002/",
                post("CxAmPlE0002"),
            ),
            (
                "https://www.instagram.com/reels/CxAmPlE0002/",
                post("CxAmPlE0002"),
            ),
            (
                "https://www.instagram.com/tv/CxAmPlE0003/",
                post("CxAmPlE0003"),
            ),
            (
                "https://m.instagram.com/reel/Cx-_mPlE002",
                post("Cx-_mPlE002"),
            ),
            (
                "https://www.instagram.com/some.user_1/p/CxAmPlE0001/",
                post("CxAmPlE0001"),
            ),
            (
                "https://www.instagram.com/some.user_1/reel/CxAmPlE0002/",
                post("CxAmPlE0002"),
            ),
            (
                "https://www.instagram.com/p/CxAmPlE0001/embed/captioned/",
                post("CxAmPlE0001"),
            ),
            ("https://instagr.am/p/CxAmPlE0001/", post("CxAmPlE0001")),
            (
                "https://www.instagr.am/reel/CxAmPlE0002",
                post("CxAmPlE0002"),
            ),
            (
                "https://www.instagram.com/share/reel/BAexampleToken",
                Some(Link::Share),
            ),
            (
                "https://www.instagram.com/share/p/BAexampleToken/",
                Some(Link::Share),
            ),
            (
                "https://www.instagram.com/share/BAexampleToken",
                Some(Link::Share),
            ),
            (
                "https://www.instagram.com/some.user_1/",
                Some(Link::Profile),
            ),
            (
                "https://instagram.com/some.user_1?hl=en",
                Some(Link::Profile),
            ),
            (
                "https://www.instagram.com/some.user_1/reels/",
                Some(Link::Profile),
            ),
            // Tags, explore and the rest belong to nobody here.
            ("https://www.instagram.com/about/", None),
            ("https://www.instagram.com/direct/", None),
            ("https://www.instagram.com/favicon.ico", None),
            ("https://www.instagram.com/robots.txt", None),
            ("https://www.instagram.com/some.user_1/saved/", None),
            ("https://www.instagram.com/explore/tags/sunset/", None),
            ("https://www.instagram.com/explore/", None),
            ("https://www.instagram.com/reels/", None),
            ("https://www.instagram.com/reels/audio/123456789/", None),
            ("https://www.instagram.com/share/", None),
            ("https://www.instagram.com/p/", None),
            ("https://www.instagram.com/p/bad%20code/", None),
            ("https://www.instagram.com/accounts/p/CxAmPlE0001/", None),
            ("https://www.instagram.com/", None),
            ("https://help.instagram.com/p/CxAmPlE0001/", None),
            ("https://instagram.com.example/p/CxAmPlE0001/", None),
            ("https://notinstagram.com/p/CxAmPlE0001/", None),
            ("ftp://instagram.com/p/CxAmPlE0001/", None),
        ] {
            assert_eq!(classify(&url(link)), want, "{link}");
        }
    }

    #[test]
    fn stories_and_highlights_are_recognised() {
        for link in [
            "https://www.instagram.com/stories/some.user_1/",
            "https://www.instagram.com/stories/some.user_1/3000000000000000001/",
            "https://www.instagram.com/stories/highlights/18000000000000001/",
            "https://www.instagram.com/s/aGlnaGxpZ2h0OjE4MDAwMDAwMDAwMDAwMDAx",
        ] {
            assert_eq!(classify(&url(link)), Some(Link::Story), "{link}");
        }
        assert_eq!(classify(&url("https://www.instagram.com/stories/")), None);
    }

    #[test]
    fn the_page_holds_the_post() {
        let none = PatchSet::new();
        let media = page_media(VIDEO_PAGE, &none).expect("the post");
        assert_eq!(media["code"], "CxAmPlE0001");
        assert_eq!(media["if_not_gated_logged_out"]["media_type"], 2);

        // No block names a post: a page of something else.
        assert_eq!(page_media(MISSING_PAGE, &none), None);
        assert_eq!(page_media("<html><body>nothing</body></html>", &none), None);
        // The key in running text is not the post.
        let prose = r#"<script type="application/json">{"note":"xig_polaris_media"}</script>"#;
        assert_eq!(page_media(prose, &none), None);
        // A block that is cut off is skipped, not fatal.
        let cut = r#"<script type="application/json">{"xig_polaris_media":{"code":</script>"#;
        assert_eq!(page_media(cut, &none), None);

        // A renamed key is a patch away.
        let renamed = VIDEO_PAGE.replace(MEDIA_KEY, "some_new_media");
        assert_eq!(page_media(&renamed, &none), None);
        let mut patches = PatchSet::new();
        patches.set(ID, "media_key", "some_new_media".into());
        let media = page_media(&renamed, &patches).expect("the post");
        assert_eq!(media["code"], "CxAmPlE0001");
    }

    #[test]
    fn a_video_post() {
        let Extraction::Media(info) = read(VIDEO_PAGE, "CxAmPlE0001").expect("video") else {
            panic!("expected media");
        };
        assert_eq!(info.extractor, "instagram");
        assert_eq!(info.id, "CxAmPlE0001");
        assert_eq!(info.title, "First light over the harbour ⛵");
        assert_eq!(
            info.webpage_url.as_str(),
            "https://www.instagram.com/p/CxAmPlE0001/"
        );
        assert!(
            info.description
                .as_deref()
                .is_some_and(|d| d.ends_with("#morning #harbour"))
        );
        assert_eq!(info.timestamp, Some(1_790_000_000));
        assert_eq!(info.duration_ms, Some(12_345));
        let uploader = info.uploader.as_ref().expect("uploader");
        assert_eq!(uploader.name, "Sample Studio");
        assert_eq!(uploader.id.as_deref(), Some("sample.studio"));
        assert_eq!(
            uploader.url.as_ref().map(Url::as_str),
            Some("https://www.instagram.com/sample.studio/")
        );
        assert_eq!(info.http_headers["Referer"], "https://www.instagram.com/");

        // Every listed cover, and the whole frame is the best of them.
        assert_eq!(info.thumbnails.len(), 3);
        let cover = info.best_thumbnail().expect("cover");
        assert_eq!((cover.width, cover.height), (Some(1080), Some(1350)));
        assert!(cover.url.path().ends_with("/cover-0001.jpg"));

        let [video, encoding] = info.formats.as_slice() else {
            panic!("two formats: {:?}", info.formats);
        };
        assert_eq!(encoding.id, "dash-1v");
        assert_eq!(encoding.kind, FormatKind::VideoOnly);
        assert_eq!((encoding.width, encoding.height), (Some(1080), Some(1350)));
        assert_eq!(video.id, "video");
        assert_eq!(video.kind, FormatKind::Muxed);
        assert_eq!(video.protocol, Protocol::Http);
        assert_eq!(video.ext, "mp4");
        assert!(video.url.path().ends_with("/clip-0001.mp4"));
        // The post is 1080 by 1350. The file is its 720 encoding.
        assert_eq!((video.width, video.height), (Some(720), Some(900)));
        assert_eq!(video.note, None);
    }

    /// A video link whose encoding tag is `tag`, packed as the site packs it.
    fn tagged(tag: &str) -> Url {
        const ABC: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let about = serde_json::json!({ "vencode_tag": tag, "duration_s": 4 }).to_string();
        let mut packed = String::new();
        for chunk in about.as_bytes().chunks(3) {
            let n = chunk
                .iter()
                .fold(0u32, |n, byte| (n << 8) | u32::from(*byte))
                << (8 * (3 - chunk.len()));
            for i in 0..4 {
                if i <= chunk.len() {
                    packed.push(ABC[(n >> (18 - 6 * i)) as usize & 63] as char);
                } else {
                    packed.push('=');
                }
            }
        }
        let mut link = url("https://media.instagram.example/o1/v/clip.mp4?_nc_cat=1");
        link.query_pairs_mut()
            .append_pair("efg", &packed)
            .append_pair("ccb", "17-1");
        link
    }

    #[test]
    fn the_size_of_a_file_comes_from_its_link() {
        let none = PatchSet::new();
        // The reel checked on 2026-12-25: a post of 720 by 1280 whose file
        // says 480 by 854 in its own header.
        let reel = tagged("xpv_progressive.INSTAGRAM.CLIPS.C3.480.dash_baseline_2_v1");
        assert_eq!(encoded_short_side(&reel, &none), Some(480));
        assert_eq!(file_size(&reel, (720, 1280), &none), (480, 854));
        // A square carousel video in full size.
        let square = tagged("xpv_progressive.INSTAGRAM.CAROUSEL_ITEM.C3.640.dash_baseline_1_v1");
        assert_eq!(file_size(&square, (640, 640), &none), (640, 640));
        // A wide video: the number is taken as the shorter side there too.
        let wide = tagged("xpv_progressive.INSTAGRAM.FEED.C3.720.dash_baseline_1_v1");
        assert_eq!(file_size(&wide, (1920, 1080), &none), (1280, 720));
        // Never larger than the post.
        assert_eq!(file_size(&wide, (640, 360), &none), (640, 360));

        // A tag whose plus signs were not escaped.
        let plain = url("https://media.instagram.example/o1/v/clip.mp4\
             ?efg=eyJ2ZW5jb2RlX3RhZyI6ImF4Pn4+fi40ODAuYiJ9");
        assert_eq!(file_size(&plain, (720, 1280), &none), (480, 854));

        // No tag, or one that says nothing: the post's size stands.
        let bare = url("https://media.instagram.example/o1/v/clip.mp4?ccb=17-1");
        assert_eq!(file_size(&bare, (720, 1280), &none), (720, 1280));
        let wordy = tagged("xpv_progressive.INSTAGRAM.CLIPS.C3.dash_baseline_2_v1");
        assert_eq!(file_size(&wordy, (720, 1280), &none), (720, 1280));
        let broken = url("https://media.instagram.example/o1/v/clip.mp4?efg=%7Bnot-base64%7D");
        assert_eq!(file_size(&broken, (720, 1280), &none), (720, 1280));

        // Renamed, both are a patch away.
        let renamed = url(&reel.as_str().replace("efg=", "tag="));
        assert_eq!(file_size(&renamed, (720, 1280), &none), (720, 1280));
        let mut patches = PatchSet::new();
        patches.set(ID, "encoding_param", "tag".into());
        assert_eq!(file_size(&renamed, (720, 1280), &patches), (480, 854));
        patches.set(ID, "encoding_key", "other_tag".into());
        assert_eq!(file_size(&renamed, (720, 1280), &patches), (720, 1280));
    }

    #[test]
    fn versions_with_files_of_their_own_are_formats_worst_to_best() {
        let none = PatchSet::new();
        let mut media = page_media(VIDEO_PAGE, &none).expect("the post");
        let version = |kind: Value, tag: &str, name: &str| {
            let link = tagged(tag).as_str().replace("clip.mp4", name);
            serde_json::json!({ "type": kind, "url": link })
        };
        media["if_not_gated_logged_out"]["video_dash_manifest"] = Value::Null;
        media["if_not_gated_logged_out"]["video_versions"] = serde_json::json!([
            version(101.into(), "xpv_progressive.INSTAGRAM.FEED.C3.1080.dash_baseline_1_v1", "a.mp4"),
            version(102.into(), "xpv_progressive.INSTAGRAM.FEED.C3.720.dash_baseline_2_v1", "b.mp4"),
            // The same file listed again, as the site does today.
            version(103.into(), "xpv_progressive.INSTAGRAM.FEED.C3.720.dash_baseline_2_v1", "b.mp4"),
            version(103.into(), "xpv_progressive.INSTAGRAM.FEED.C3.480.dash_baseline_3_v1", "c.mp4"),
            // A type named twice keeps its first file, so ids stay unique.
            version(103.into(), "xpv_progressive.INSTAGRAM.FEED.C3.360.dash_baseline_4_v1", "d.mp4"),
            version(Value::Null, "xpv_progressive.INSTAGRAM.FEED.C3.240.dash_baseline_5_v1", "e.mp4"),
            { "type": 104, "url": "not a link" },
        ]);
        let Extraction::Media(info) = from_json(&media, "CxAmPlE0001", &none).expect("video")
        else {
            panic!("expected media");
        };
        let listed: Vec<_> = info
            .formats
            .iter()
            .map(|f| (f.id.as_str(), f.width, f.height))
            .collect();
        assert_eq!(
            listed,
            [
                ("video-0", Some(240), Some(300)),
                ("video-103", Some(480), Some(600)),
                ("video-102", Some(720), Some(900)),
                ("video-101", Some(1080), Some(1350)),
            ]
        );
        assert!(info.formats[1].url.path().ends_with("/c.mp4"));
        let best = Selector::parse("b")
            .expect("selector")
            .select(&info.formats, info.duration_ms);
        assert!(matches!(best, Some(Selection::Single(f)) if f.id == "video-101"));
    }

    #[test]
    fn a_video_without_listed_covers_shows_its_display_picture() {
        let mut media = page_media(VIDEO_PAGE, &PatchSet::new()).expect("the post");
        media["if_not_gated_logged_out"]["image_versions2"] = Value::Null;
        let Extraction::Media(info) =
            from_json(&media, "CxAmPlE0001", &PatchSet::new()).expect("video")
        else {
            panic!("expected media");
        };
        let [cover] = info.thumbnails.as_slice() else {
            panic!("one cover: {:?}", info.thumbnails);
        };
        assert!(cover.url.as_str().contains("s640x640"));
        assert_eq!((cover.width, cover.height), (None, None));
    }

    #[test]
    fn the_length_comes_from_the_manifest() {
        let length = |manifest: &str| manifest_duration(&Value::from(manifest));
        // Both ways of writing it were seen on 2026-12-25.
        assert_eq!(
            length(
                r#"<MPD type="static" mediaPresentationDuration="PT0H0M4.967S" maxSegmentDuration="PT0H0M2.967S">"#
            ),
            Some(4_967)
        );
        assert_eq!(
            length(r#"<MPD mediaPresentationDuration="PT31.6983642578125S">"#),
            Some(31_698)
        );
        assert_eq!(length("<MPD>"), None);
        assert_eq!(length(r#"<MPD mediaPresentationDuration="soon">"#), None);
        assert_eq!(length(r#"<MPD mediaPresentationDuration="PT5S"#), None);
        assert_eq!(manifest_duration(&Value::Null), None);
    }

    #[test]
    fn a_reel() {
        let Extraction::Media(info) = read(REEL_PAGE, "CxAmPlE0002").expect("reel") else {
            panic!("expected media");
        };
        assert_eq!(info.id, "CxAmPlE0002");
        // No caption, so the title names the account.
        assert_eq!(info.title, "sample.studio on Instagram");
        assert_eq!(info.description, None);
        assert_eq!(
            info.webpage_url.as_str(),
            "https://www.instagram.com/reel/CxAmPlE0002/"
        );
        // The date arrives as text here.
        assert_eq!(info.timestamp, Some(1_790_000_100));
        assert_eq!(info.duration_ms, Some(30_000));
        // An empty full name falls back to the user name.
        assert_eq!(
            info.uploader.as_ref().expect("uploader").name,
            "sample.studio"
        );

        let video = &info.formats[0];
        assert_eq!((video.width, video.height), (Some(1080), Some(1920)));
        assert_eq!(video.kind, FormatKind::VideoOnly);
        assert_eq!(video.note.as_deref(), Some("no sound"));

        // An encoding of the same size is as good: neither has sound, and that
        // one says how many bits it has.
        let best = Selector::parse(DEFAULT_SELECTOR)
            .expect("selector")
            .select(&info.formats, info.duration_ms);
        assert!(matches!(best, Some(Selection::Single(f)) if f.id == "dash-1v"));
    }

    fn formats_of(page: &str) -> (Vec<Format>, Option<u64>) {
        match read(page, "").expect("post") {
            Extraction::Media(info) => (info.formats, info.duration_ms),
            other => panic!("expected media: {other:?}"),
        }
    }

    /// The reel checked on 2026-12-25: one direct file of 480 by 854, and a
    /// manifest with encodings up to 720 by 1280.
    #[test]
    fn a_reel_with_the_encodings_of_its_manifest() {
        let (formats, length) = formats_of(ENCODINGS_PAGE);
        let listed: Vec<_> = formats
            .iter()
            .map(|f| {
                (
                    f.id.as_str(),
                    f.kind,
                    f.width,
                    f.height,
                    f.tbr_kbps,
                    f.filesize,
                )
            })
            .collect();
        let dash = |id: &'static str, w: u32, h: u32, kbps: u32, bytes: u64| {
            let kind = FormatKind::VideoOnly;
            (id, kind, Some(w), Some(h), Some(kbps), Some(bytes))
        };
        assert_eq!(
            listed,
            [
                dash("dash-5000000000000006v", 472, 840, 102, 63_867),
                (
                    "video",
                    FormatKind::VideoOnly,
                    Some(480),
                    Some(854),
                    None,
                    None
                ),
                dash("dash-5000000000000005v", 720, 1280, 239, 148_817),
                dash("dash-5000000000000004v", 720, 1280, 510, 317_039),
                dash("dash-5000000000000003v", 720, 1280, 1036, 643_559),
                dash("dash-5000000000000002v", 720, 1280, 1966, 1_220_768),
                dash("dash-5000000000000001v", 720, 1280, 3140, 1_949_801),
            ]
        );
        // The same every time the page is read.
        assert_eq!(formats, formats_of(ENCODINGS_PAGE).0);

        let best = &formats[6];
        assert_eq!(best.protocol, Protocol::Http);
        assert_eq!(best.ext, "mp4");
        assert_eq!(best.vcodec.as_deref(), Some("avc1.64001F"));
        assert_eq!(best.acodec, None);
        assert_eq!(best.fps, Some(30.0));
        assert_eq!(best.note.as_deref(), Some("no sound"));
        // The link is the manifest's, with its `&amp;` decoded.
        assert_eq!(
            best.url.as_str(),
            "https://media.instagram.example/o1/v/t2/f2/m86/reel-1.mp4?_nc_cat=100&ccb=17-1&_nc_sid=example"
        );
        // Nothing here has sound, so none is a lesser file for lacking it and
        // the largest is the choice.
        for selector in [DEFAULT_SELECTOR, "bv", "bv*"] {
            let selector = Selector::parse(selector).expect("selector");
            let picked = selector.select(&formats, length);
            assert!(
                matches!(picked, Some(Selection::Single(f)) if f.id == best.id),
                "{picked:?}"
            );
        }
    }

    /// The reel with sound checked on 2026-12-25: the direct file and the
    /// manifest's largest encoding share a path, and are two files.
    #[test]
    fn a_reel_with_sound_lists_every_file_with_its_own_figures() {
        let (formats, length) = formats_of(SOUND_PAGE);
        let listed: Vec<_> = formats
            .iter()
            .map(|f| (f.id.as_str(), f.kind, f.width.zip(f.height), f.filesize))
            .collect();
        let video = FormatKind::VideoOnly;
        assert_eq!(
            listed,
            [
                (
                    "dash-5000000000000006a",
                    FormatKind::AudioOnly,
                    None,
                    Some(221_135)
                ),
                (
                    "dash-5000000000000005v",
                    video,
                    Some((240, 426)),
                    Some(207_035)
                ),
                (
                    "dash-5000000000000004v",
                    video,
                    Some((240, 426)),
                    Some(391_979)
                ),
                (
                    "dash-5000000000000003v",
                    video,
                    Some((322, 572)),
                    Some(755_239)
                ),
                (
                    "dash-5000000000000002v",
                    video,
                    Some((504, 896)),
                    Some(1_609_552)
                ),
                ("video", FormatKind::Muxed, Some((720, 1280)), None),
                (
                    "dash-5000000000000001v",
                    video,
                    Some((720, 1280)),
                    Some(3_030_145)
                ),
            ]
        );

        let sound = &formats[0];
        assert_eq!(sound.ext, "m4a");
        assert_eq!(sound.acodec.as_deref(), Some("mp4a.40.2"));
        assert_eq!((sound.vcodec.as_ref(), sound.note.as_ref()), (None, None));
        assert_eq!(sound.tbr_kbps, Some(131));

        // One path, two links. The page gives no size, bitrate or codec for
        // the direct file, so none is shown.
        let (direct, largest) = (&formats[5], &formats[6]);
        assert_eq!(direct.url.path(), largest.url.path());
        assert_ne!(direct.url, largest.url);
        assert_eq!((direct.tbr_kbps, direct.fps), (None, None));
        assert_eq!((direct.vcodec.as_ref(), direct.note.as_ref()), (None, None));

        let select = |s: &str| {
            Selector::parse(s)
                .expect("selector")
                .select(&formats, length)
        };
        assert!(matches!(select("bv"), Some(Selection::Single(f)) if f.id == largest.id));
        assert!(matches!(
            select("bv+ba"),
            Some(Selection::Merge { video, audio })
                if video.id == largest.id && audio.id == sound.id
        ));
    }

    #[test]
    fn odd_manifests() {
        let set = |attrs: &str, body: &str| {
            manifest_encodings(&format!(
                "<MPD><Period><AdaptationSet {attrs}>{body}</AdaptationSet></Period></MPD>"
            ))
        };
        let base = "<BaseURL>https://media.example/a.mp4</BaseURL>";
        let one = format!(r#"<Representation id="1">{base}</Representation>"#);

        // Shared attributes on the set, single quotes, a `>` in a value.
        let found = set(
            r#"note="a > b" mimeType='video/mp4' width = "640" height="0" frameRate="1/0""#,
            &one,
        );
        assert_eq!(found.len(), 1);
        assert_eq!((found[0].width, found[0].height), (Some(640), None));
        assert_eq!((found[0].fps, found[0].filesize), (None, None));

        // An id that comes twice counts once, whatever else differs.
        assert_eq!(set(r#"mimeType="video/mp4""#, &one.repeat(3)).len(), 1);
        // Neither picture nor sound, no type, encrypted.
        assert!(set(r#"mimeType="text/vtt""#, &one).is_empty());
        assert!(set("", &one).is_empty());
        let locked = format!(r#"<ContentProtection schemeIdUri="x"/>{one}"#);
        assert!(set(r#"mimeType="video/mp4""#, &locked).is_empty());
        // No id, no link, a link that is none, an empty element.
        for body in [
            format!("<Representation>{base}</Representation>"),
            r#"<Representation id="1"></Representation>"#.to_owned(),
            r#"<Representation id="1"><BaseURL>a.mp4</BaseURL></Representation>"#.to_owned(),
            r#"<Representation id="1"><BaseURL>file:///a.mp4</BaseURL></Representation>"#
                .to_owned(),
            r#"<Representation id="1"/>"#.to_owned(),
        ] {
            assert!(set(r#"mimeType="video/mp4""#, &body).is_empty(), "{body}");
        }
        // However many there are, a bounded number is read.
        let many: String = (0..500)
            .map(|n| format!(r#"<Representation id="{n}">{base}</Representation>"#))
            .collect();
        assert_eq!(
            set(r#"mimeType="video/mp4""#, &many).len(),
            MANIFEST_ENCODINGS
        );
        assert!(manifest_encodings(&format!("{}{many}", " ".repeat(MANIFEST_BYTES))).is_empty());
    }

    #[test]
    fn broken_manifests_never_panic() {
        for page in [ENCODINGS_PAGE, SOUND_PAGE] {
            let media = page_media(page, &PatchSet::new()).expect("the post");
            let manifest = media["if_not_gated_logged_out"]["video_dash_manifest"]
                .as_str()
                .expect("manifest");
            let all = manifest_encodings(manifest).len();
            assert_eq!(all, 6);
            for cut in (0..manifest.len()).filter(|i| manifest.is_char_boundary(*i)) {
                assert!(manifest_encodings(&manifest[..cut]).len() <= all);
                manifest_encodings(&manifest[cut..]);
                // Every fifth place is plenty for the slower part.
                if cut % 5 != 0 {
                    continue;
                }
                // One character swapped for something awkward.
                let Some(after) = manifest[cut..].chars().next().map(char::len_utf8) else {
                    continue;
                };
                for odd in ["", "<", ">", "\"", "'", "/", "&", "=", "é", "\0"] {
                    let broken = format!("{}{odd}{}", &manifest[..cut], &manifest[cut + after..]);
                    assert!(manifest_encodings(&broken).len() <= all, "{cut} {odd:?}");
                }
            }
        }
        for junk in [
            "",
            "<",
            "<AdaptationSet",
            "<AdaptationSet>",
            "<AdaptationSet/>",
            "</AdaptationSet>",
            "<AdaptationSet é='1'>é<Representation é=é></Representation></AdaptationSet>",
            "<AdaptationSet a=\"><Representation></AdaptationSet>",
        ] {
            assert!(manifest_encodings(junk).is_empty(), "{junk}");
        }
    }

    #[test]
    fn a_post_without_its_data_asks_for_an_update() {
        // The key the post sits under was renamed.
        let media = serde_json::json!({ "code": "CxAmPlE0001", "some_new_key": {} });
        let err = from_json(&media, "CxAmPlE0001", &PatchSet::new()).expect_err("unknown");
        assert!(err.to_string().contains("may need an update"), "{err}");
        let mut patches = PatchSet::new();
        patches.set(ID, "shown_key", "some_new_key".into());
        // Found again with a patch: a post with nothing to fetch in it.
        let err = from_json(&media, "CxAmPlE0001", &patches).expect_err("empty");
        assert!(matches!(err, ExtractError::NoMedia(_)), "{err}");
    }

    #[test]
    fn a_picture_is_named_after_a_sentence() {
        let page = PICTURE_PAGE.replace("yellow wall", "yellow wall.");
        let Extraction::File(file) = read(&page, "CxAmPlE0003").expect("picture") else {
            panic!("expected a file");
        };
        assert_eq!(file.name, "Blue door, yellow wall.jpg");
    }

    #[test]
    fn a_picture_post_is_a_file() {
        let Extraction::File(file) = read(PICTURE_PAGE, "CxAmPlE0003").expect("picture") else {
            panic!("expected a file");
        };
        assert_eq!(file.extractor, "instagram");
        assert_eq!(file.name, "Blue door, yellow wall.jpg");
        // The whole picture, not one of the scaled ones.
        assert!(file.url.path().ends_with("/picture-0003.jpg"));
        assert!(file.url.as_str().contains("stp=dst-jpg_e35_tt6&"));
        assert_eq!(
            file.webpage_url.as_str(),
            "https://www.instagram.com/p/CxAmPlE0003/"
        );
        assert_eq!(file.http_headers["Referer"], "https://www.instagram.com/");

        // Without candidates the display picture is what there is.
        let mut media = page_media(PICTURE_PAGE, &PatchSet::new()).expect("the post");
        media["if_not_gated_logged_out"]["image_versions2"] = Value::Null;
        let Extraction::File(file) =
            from_json(&media, "CxAmPlE0003", &PatchSet::new()).expect("picture")
        else {
            panic!("expected a file");
        };
        assert!(file.url.as_str().contains("s640x640"));
    }

    #[test]
    fn a_video_without_its_link_is_not_swapped_for_its_cover() {
        let mut media = page_media(VIDEO_PAGE, &PatchSet::new()).expect("the post");
        media["if_not_gated_logged_out"]["video_versions"] = Value::Null;
        // The manifest's encodings are still the post's video.
        let left = from_json(&media, "CxAmPlE0001", &PatchSet::new()).expect("the encodings");
        assert!(matches!(left, Extraction::Media(info) if info.formats.len() == 1));
        media["if_not_gated_logged_out"]["video_dash_manifest"] = Value::Null;
        let err = from_json(&media, "CxAmPlE0001", &PatchSet::new()).expect_err("no media");
        assert!(matches!(err, ExtractError::NoMedia(_)), "{err}");
    }

    #[test]
    fn a_carousel_keeps_the_order_of_the_post() {
        let Extraction::Playlist(list) = read(CAROUSEL_PAGE, "CxAmPlE0004").expect("carousel")
        else {
            panic!("expected a playlist");
        };
        assert_eq!(list.extractor, "instagram");
        assert_eq!(list.id, "CxAmPlE0004");
        assert_eq!(list.title.as_deref(), Some("A weekend at the market"));
        assert_eq!(
            list.webpage_url.as_str(),
            "https://www.instagram.com/p/CxAmPlE0004/"
        );

        // Picture, video, picture, video.
        let [
            PlaylistEntry::Url { url: first, .. },
            PlaylistEntry::Media(second),
            PlaylistEntry::Url { url: third, .. },
            PlaylistEntry::Media(fourth),
        ] = list.entries.as_slice()
        else {
            panic!("entries: {:?}", list.entries);
        };
        assert!(first.path().ends_with("/slide-0004-1.jpg"));
        assert!(first.as_str().contains("stp=dst-jpg_e35_tt6&"));
        assert!(third.path().ends_with("/slide-0004-3.webp"));

        // Known by the site's number for the slide, and called by its place.
        assert_eq!(second.id, "CxAmPlE0004-3000000000000000042");
        assert_eq!(second.title, "A weekend at the market (2)");
        assert_eq!(
            second.webpage_url.as_str(),
            "https://www.instagram.com/p/CxAmPlE0004/?img_index=2"
        );
        assert!(second.formats[0].url.path().ends_with("/slide-0004-2.mp4"));
        assert_eq!(second.duration_ms, Some(8_500));
        assert!(
            second.thumbnails[0]
                .url
                .path()
                .ends_with("/slide-0004-2.jpg")
        );
        // What a slide lacks comes from the post.
        assert_eq!(second.timestamp, Some(1_790_000_300));
        assert_eq!(
            second.uploader.as_ref().and_then(|u| u.id.as_deref()),
            Some("sample.gallery")
        );
        assert!(
            second
                .description
                .as_deref()
                .is_some_and(|d| d.ends_with("#market"))
        );
        assert_eq!(second.http_headers["Referer"], "https://www.instagram.com/");

        assert_eq!(fourth.id, "CxAmPlE0004-3000000000000000044");
        let wide = &fourth.formats[0];
        assert_eq!(wide.id, "video");
        assert!(wide.url.path().ends_with("/slide-0004-4.mp4"));
        // A post of 1920 by 1080 whose file is the 720 encoding.
        assert_eq!((wide.width, wide.height), (Some(1280), Some(720)));
        assert_eq!(
            (second.formats[0].width, second.formats[0].height),
            (Some(640), Some(640))
        );
        assert_eq!(fourth.duration_ms, Some(61_200));
    }

    #[test]
    fn a_slide_keeps_its_id_when_others_come_and_go() {
        /// The ids of the slides by the numbers in their files' names.
        fn read(slides: &[Value]) -> Vec<(String, String)> {
            let mut media = page_media(CAROUSEL_PAGE, &PatchSet::new()).expect("the post");
            media["if_not_gated_logged_out"]["carousel_media"] = slides.into();
            let post = from_json(&media, "CxAmPlE0004", &PatchSet::new());
            let Ok(Extraction::Playlist(list)) = post else {
                panic!("expected a playlist, got {post:?}");
            };
            let ids = list.entries.into_iter().map(|entry| match entry {
                PlaylistEntry::Media(info) => (info.formats[0].url.path().to_owned(), info.id),
                other => panic!("{other:?}"),
            });
            ids.collect()
        }

        let media = page_media(CAROUSEL_PAGE, &PatchSet::new()).expect("the post");
        let example = &media["if_not_gated_logged_out"]["carousel_media"][1];
        let slide = |n: u32, id: &str| {
            let mut slide = example.clone();
            slide["pk"] = format!("30000000000000000{n}").into();
            slide["code"] = format!("CxAmPlS00{n}").into();
            slide["video_dash_manifest"] = Value::Null;
            // Each reading has other passes.
            let link = format!("https://media.example/{n}.mp4?oh={id}");
            slide["video_versions"] = serde_json::json!([{ "type": 101, "url": link }]);
            slide
        };
        // The site's number for each, its shortcode, or nothing of its own.
        for missing in [&[][..], &["pk"], &["pk", "code"]] {
            let slides = |numbers: &[u32], pass: &str| {
                let slides = numbers.iter().map(|n| {
                    let mut slide = slide(*n, pass);
                    for field in missing {
                        slide[*field] = Value::Null;
                    }
                    slide
                });
                read(&slides.collect::<Vec<_>>())
            };
            let before = slides(&[11, 12, 13, 14], "a");
            // One is new in front, and one is gone.
            let after = slides(&[10, 11, 13, 14], "b");
            assert_eq!(after[1..], [&before[..1], &before[2..]].concat());
            assert!(before.iter().all(|(_, id)| *id != after[0].1));
            assert_eq!(slides(&[13], "c"), before[2..3]);
            for read in [before, after] {
                let ids: std::collections::HashSet<_> = read.iter().map(|(_, id)| id).collect();
                assert_eq!(ids.len(), 4, "{read:?}");
            }
        }
    }

    #[test]
    fn a_carousel_with_nothing_to_fetch_has_no_media() {
        let mut media = page_media(CAROUSEL_PAGE, &PatchSet::new()).expect("the post");
        // One video whose link is gone.
        media["if_not_gated_logged_out"]["carousel_media"] =
            serde_json::json!([{ "media_type": 2, "display_uri": "https://media.example/a.jpg" }]);
        let err = from_json(&media, "CxAmPlE0004", &PatchSet::new()).expect_err("no media");
        assert!(matches!(err, ExtractError::NoMedia(_)), "{err}");
    }

    #[test]
    fn a_post_held_back_from_anonymous_visitors_needs_signing_in() {
        let err = read(GATED_PAGE, "CxAmPlE0005").expect_err("held back");
        assert!(matches!(err, ExtractError::LoginRequired), "{err}");
        // The same when the page names no post object at all.
        let err = from_json(&Value::Null, "CxAmPlE0005", &PatchSet::new()).expect_err("null");
        assert!(matches!(err, ExtractError::LoginRequired), "{err}");
    }

    #[test]
    fn a_missing_post_is_not_found() {
        let err = read(MISSING_PAGE, "CxAmPlE0006").expect_err("missing");
        assert!(matches!(err, ExtractError::NotFound), "{err}");
    }

    #[test]
    fn a_page_of_something_else_asks_for_an_update() {
        let err = read("<html><body>nothing</body></html>", "CxAmPlE0001").expect_err("unknown");
        assert!(matches!(err, ExtractError::Parse { .. }), "{err}");
        assert!(err.to_string().contains("may need an update"), "{err}");
    }

    #[test]
    fn the_not_available_view_is_recognised() {
        let none = PatchSet::new();
        assert_eq!(page_media(MISSING_PAGE, &none), None);
        assert!(is_missing_view(MISSING_PAGE, &none));
        // The pages of posts name that view too, in a table of the web
        // app's pages. That is not the view.
        for page in [VIDEO_PAGE, GATED_PAGE] {
            assert!(!is_missing_view(page, &none));
        }
        let listed = r#"{"553648129.polaris.httpErrorPage":20.5,"tracePolicy":"polaris.postPage"}"#;
        assert!(!is_missing_view(listed, &none));

        // A renamed view is a patch away; an empty marker matches nothing.
        let mut patches = PatchSet::new();
        patches.set(
            ID,
            "missing_marker",
            r#""tracePolicy":"polaris.postPage""#.into(),
        );
        assert!(is_missing_view(VIDEO_PAGE, &patches));
        patches.set(ID, "missing_marker", "".into());
        assert!(!is_missing_view(MISSING_PAGE, &patches));
    }

    #[test]
    fn failed_requests_by_status() {
        use allmedia_net::{NetError, StatusCode};
        let failed = |status: u16| {
            let net = NetError::Status {
                status: StatusCode::from_u16(status).expect("status"),
                url: Box::new(url("https://www.instagram.com/p/CxAmPlE0001/")),
                retry_after: None,
            };
            by_status(ExtractError::Net(net))
        };
        assert!(matches!(failed(404), ExtractError::NotFound));
        assert!(matches!(failed(410), ExtractError::NotFound));
        // Waiting does not turn an anonymous visitor into a signed-in one.
        assert!(matches!(failed(401), ExtractError::LoginRequired));
        assert!(matches!(failed(429), ExtractError::RateLimited));
        assert!(matches!(failed(403), ExtractError::Refused(_)));
        // Anything else stays what it was.
        assert_eq!(failed(500).http_status(), Some(500));
        assert!(matches!(by_status(ExtractError::Drm), ExtractError::Drm));
    }

    #[test]
    fn the_sign_in_page_is_recognised() {
        assert!(is_login_page(&url(
            "https://www.instagram.com/accounts/login/?next=%2Fp%2FCxAmPlE0001%2F"
        )));
        assert!(!is_login_page(&url(
            "https://www.instagram.com/p/CxAmPlE0001/"
        )));
    }

    #[test]
    fn requests_go_to_the_patched_base() {
        let none = PatchSet::new();
        assert_eq!(
            api_url(&none, "/p/CxAmPlE0001/").expect("url").as_str(),
            "https://www.instagram.com/p/CxAmPlE0001/"
        );
        let mut patches = PatchSet::new();
        patches.set(ID, "api_base", "http://127.0.0.1:8080/".into());
        assert_eq!(
            api_url(&patches, "/p/CxAmPlE0001/").expect("url").as_str(),
            "http://127.0.0.1:8080/p/CxAmPlE0001/"
        );
        patches.set(ID, "api_base", "not a link".into());
        assert!(matches!(
            api_url(&patches, "/p/CxAmPlE0001/"),
            Err(ExtractError::Parse { .. })
        ));
    }
}
