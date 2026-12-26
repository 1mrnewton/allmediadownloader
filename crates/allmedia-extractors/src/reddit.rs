//! Reddit posts (reddit.com, redd.it, v.redd.it). See `docs/extractors/reddit.md`.

use allmedia_extract::{
    BoxFuture, ExtractCx, ExtractError, Extraction, Extractor, PatchSet, Url, host_matches, html,
    types::{Author, FileInfo, Format, FormatKind, MediaInfo, Playlist, PlaylistEntry, Thumbnail},
    util::{
        TITLE_CHARS, ext_from_url, is_media_ext, new_format, new_media, new_thumbnail,
        small_number, text, title_from_text,
    },
};
use serde_json::Value;

use crate::streams;

const ID: &str = "reddit";

/// Defaults for values kept in the [`PatchSet`].
const WEB_BASE: &str = "https://www.reddit.com";
const EMBED_BASE: &str = "https://embed.reddit.com";
const JSON_SUFFIX: &str = ".json?raw_json=1";
/// Empty: the app's own User-Agent.
const USER_AGENT: &str = "";
const VIDEO_BASE: &str = "https://v.redd.it";
const IMAGE_BASE: &str = "https://i.redd.it";
/// On the page Reddit shows to networks it doesn't answer.
const BLOCKED_TEXT: &str = "blocked by network security";

/// The note on the formats of a video whose post is unknown. Only the post
/// lists the plain files.
const POST_HAS_FILES: &str = "the post's own link offers files with sound";

/// The note on the formats of a crosspost that only names the video. Reddit
/// doesn't say which post it was made from.
const ORIGINAL_HAS_FILES: &str = "crosspost; the original post's link offers files with sound";

/// Reddit posts: hosted videos, GIFs, pictures, galleries and link posts.
#[derive(Debug, Clone, Copy, Default)]
pub struct Reddit;

/// What a Reddit link points at.
#[derive(Debug, PartialEq, Eq)]
enum Link {
    /// A post. `community` is the path it was given under (`r/pics`,
    /// `user/someone`), if the link says.
    Post {
        community: Option<String>,
        id: String,
    },
    /// A hosted video by its own id, which is not the post's id.
    Video(String),
    /// A share link: an HTTP redirect to the post.
    Share,
    /// The front page, a community, a user, a search: many posts.
    Listing,
}

/// Pages that sort or filter a listing.
fn is_listing_tab(s: &str) -> bool {
    matches!(
        s,
        "hot" | "new" | "top" | "best" | "rising" | "controversial" | "gilded" | "search"
    )
}

fn classify(url: &Url) -> Option<Link> {
    let is_id = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric());
    let is_name = |s: &str| {
        !s.is_empty()
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    };
    let post = |community: Option<String>, id: &str| {
        is_id(id).then(|| Link::Post {
            community,
            id: id.to_ascii_lowercase(),
        })
    };
    let parts: Vec<&str> = url.path_segments()?.filter(|s| !s.is_empty()).collect();

    if host_matches(url, "redd.it") {
        return match (url.host_str()?, parts.as_slice()) {
            ("redd.it" | "www.redd.it", [id]) => post(None, id),
            ("v.redd.it", [id]) if is_id(id) => Some(Link::Video((*id).to_owned())),
            // i.redd.it and preview.redd.it are plain files.
            _ => None,
        };
    }
    if !host_matches(url, "reddit.com") {
        return None;
    }
    match parts.as_slice() {
        ["r", name, "comments", id, ..] if is_name(name) => post(Some(format!("r/{name}")), id),
        ["user" | "u", name, "comments", id, ..] if is_name(name) => {
            post(Some(format!("user/{name}")), id)
        }
        ["comments", id, ..] | ["gallery", id] => post(None, id),
        ["video", id] if is_id(id) => Some(Link::Video((*id).to_owned())),
        ["r" | "user" | "u", name, "s", code] if is_name(name) && is_id(code) => Some(Link::Share),

        [] | ["r", "popular" | "all"] => Some(Link::Listing),
        [tab] if is_listing_tab(tab) => Some(Link::Listing),
        // Several communities can share a page: `r/aww+pics`.
        ["r", names] if names.split('+').all(is_name) => Some(Link::Listing),
        ["r", names, tab] if names.split('+').all(is_name) && is_listing_tab(tab) => {
            Some(Link::Listing)
        }
        ["user" | "u", name] if is_name(name) => Some(Link::Listing),
        ["user" | "u", name, "submitted" | "comments" | "overview"] if is_name(name) => {
            Some(Link::Listing)
        }
        // A user's own collection of communities.
        ["user" | "u", name, "m", list] if is_name(name) && is_name(list) => Some(Link::Listing),
        _ => None,
    }
}

impl Extractor for Reddit {
    fn id(&self) -> &'static str {
        ID
    }

    fn matches(&self, url: &Url) -> bool {
        classify(url).is_some()
    }

    fn extract<'a>(
        &'a self,
        cx: &'a ExtractCx,
        url: &'a Url,
    ) -> BoxFuture<'a, Result<Extraction, ExtractError>> {
        Box::pin(async move {
            match classify(url) {
                Some(Link::Post { community, id }) => post(cx, community.as_deref(), &id).await,
                Some(Link::Video(id)) => video(cx, &id, url).await,
                Some(Link::Share) => share(cx, url).await,
                Some(Link::Listing) => Err(ExtractError::NotSupported("Reddit listings")),
                None => Err(ExtractError::Unsupported(url.clone())),
            }
        })
    }
}

/// Fetches a post and opens the streams of its videos.
async fn post(
    cx: &ExtractCx,
    community: Option<&str>,
    id: &str,
) -> Result<Extraction, ExtractError> {
    let mut found = read_post(cx, community, id).await?;
    match &mut found {
        Extraction::Media(info) => info.http_headers.extend(media_headers(cx)),
        Extraction::File(file) => file.http_headers.extend(media_headers(cx)),
        Extraction::Playlist(list) => {
            for entry in &mut list.entries {
                if let PlaylistEntry::Media(info) = entry {
                    info.http_headers.extend(media_headers(cx));
                }
            }
        }
        _ => {}
    }
    streams::open(cx, found).await
}

/// Fetches a post: its embed page, then its JSON form if the embed page has
/// no answer.
async fn read_post(
    cx: &ExtractCx,
    community: Option<&str>,
    id: &str,
) -> Result<Extraction, ExtractError> {
    // The embed page insists on a community, but finds the post by its id
    // whichever is named.
    let community = community.unwrap_or("r/reddit");
    let base = cx.patches().str(ID, "embed_base", EMBED_BASE);
    let embed = address(&format!("{base}/{community}/comments/{id}/"))?;
    // Without any reply, asking elsewhere would not help.
    let reply = fetch(cx, &embed).await?;
    let reason = match reply.refused {
        None => match from_embed(&reply.body, cx.patches()) {
            Ok(found) => return Ok(found),
            Err(e) => e,
        },
        // Nor would it be polite.
        Some(e @ ExtractError::RateLimited) => return Err(e),
        Some(e) => e,
    };

    let base = cx.patches().str(ID, "web_base", WEB_BASE);
    let suffix = cx.patches().str(ID, "json_suffix", JSON_SUFFIX);
    let json = address(&format!("{base}/comments/{id}/{suffix}"))?;
    let reply = fetch(cx, &json).await?;
    match reply.refused {
        // Sent to the sign-in page instead of an answer.
        None if reply.url.path().starts_with("/login") => Err(reason),
        None => {
            let json = serde_json::from_str(&reply.body)
                .map_err(|e| ExtractError::parse(ID, format!("post JSON: {e}")))?;
            from_json(&json, cx.patches())
        }
        // Reddit refuses this form to whole networks, so a refusal without a
        // reason says nothing about the post; what the embed page said does.
        Some(e) => Err(match explained(&reply.body) {
            Some(why) => why,
            None if matches!(reply.status, 401 | 403) => reason,
            None => e,
        }),
    }
}

/// Fetches a hosted video by its own id. Reddit redirects it to its post,
/// which offers more: the files, the title, the author. If Reddit doesn't say
/// which post it is, the video's manifests are still there, with a note that
/// says where the rest is.
async fn video(cx: &ExtractCx, id: &str, link: &Url) -> Result<Extraction, ExtractError> {
    let base = cx.patches().str(ID, "web_base", WEB_BASE);
    let lookup = address(&format!("{base}/video/{id}"))?;
    // Without a reply there may still be one for the manifests.
    if let Ok(response) = cx.get_any(&lookup, &headers(cx)).await {
        if response.status().as_u16() == 429 {
            return Err(ExtractError::RateLimited);
        }
        // Where it leads is all we need, so the page there is not read, and
        // may be refused.
        let link = landed(response.url(), cx.patches());
        drop(response);
        if let Some(Link::Post { community, id }) = link {
            return post(cx, community.as_deref(), &id).await;
        }
    }

    let mut formats = manifests(id, FormatKind::Muxed, cx.patches());
    for format in &mut formats {
        format.note = Some(POST_HAS_FILES.into());
    }
    let title = format!("Reddit video {id}");
    let mut info = new_media(ID, id, title, link.clone(), formats);
    info.http_headers.extend(media_headers(cx));
    let manifest = info.formats.first().map(|f| f.url.clone());
    match (
        streams::open_video_until(cx, &mut info, is_turned_away).await,
        manifest,
    ) {
        (Ok(()), _) => Ok(Extraction::Media(Box::new(info))),
        (Err(e), Some(manifest)) => Err(no_video(cx, e, &manifest).await),
        (Err(e), None) => Err(e),
    }
}

/// The manifests of a video are refused together: there is none, or this
/// network gets no answer.
fn is_turned_away(error: &ExtractError) -> bool {
    matches!(error.http_status(), Some(401 | 403))
}

/// What it means that a video can't be opened by its own id. A plain 403 is
/// the answer for a video that doesn't exist, but also for a network that
/// Reddit doesn't answer. Only the body tells, so instead of the other
/// manifest, the refused one is asked for once more.
async fn no_video(cx: &ExtractCx, error: ExtractError, manifest: &Url) -> ExtractError {
    let mut body = String::new();
    if is_turned_away(&error)
        && let Ok(response) = cx.get_any(manifest, &headers(cx)).await
        && response.status_error().is_some()
    {
        body = cx.read_refusal(response).await;
    }
    match refusal(error, &body, cx.patches()) {
        ExtractError::LoginRequired => ExtractError::NotFound,
        e => e,
    }
}

/// Follows a share link to its post.
async fn share(cx: &ExtractCx, url: &Url) -> Result<Extraction, ExtractError> {
    let response = cx.get_any(url, &headers(cx)).await?;
    if response.status().as_u16() == 429 {
        return Err(ExtractError::RateLimited);
    }
    match landed(response.url(), cx.patches()) {
        // Where it leads is all we need, so the page there is not read, and
        // may be refused.
        Some(Link::Post { community, id }) => {
            drop(response);
            return post(cx, community.as_deref(), &id).await;
        }
        // An unknown code leads to the community's front page.
        Some(Link::Listing) => return Err(ExtractError::NotFound),
        // Not redirected, or to a page that is no post.
        _ => {}
    }
    let Some(error) = response.status_error() else {
        return Err(ExtractError::Refused(
            "it doesn't say which post this share link leads to; \
             use the post's full link instead"
                .into(),
        ));
    };
    let body = cx.read_refusal(response).await;
    Err(match refusal(error.into(), &body, cx.patches()) {
        ExtractError::LoginRequired => ExtractError::Refused(
            "it doesn't open this share link without signing in; \
             use the post's full link instead"
                .into(),
        ),
        e => e,
    })
}

/// What the address a redirect led to stands for.
fn landed(url: &Url, patches: &PatchSet) -> Option<Link> {
    let base = patches.str(ID, "web_base", WEB_BASE);
    match url.as_str().strip_prefix(base) {
        // On Reddit's own pages, wherever the patch set says they are.
        Some(path) if path.starts_with('/') => {
            classify(&Url::parse(&format!("{WEB_BASE}{path}")).ok()?)
        }
        _ => classify(url),
    }
}

fn address(url: &str) -> Result<Url, ExtractError> {
    Url::parse(url).map_err(|e| ExtractError::parse(ID, format!("{url}: {e}")))
}

/// A page as it came, refused or not.
struct Reply {
    /// The address after redirects.
    url: Url,
    status: u16,
    /// Set if the status is an error.
    refused: Option<ExtractError>,
    body: String,
}

/// GETs a page. An `Err` means there was no reply, or that a page that was
/// not refused broke off.
async fn fetch(cx: &ExtractCx, url: &Url) -> Result<Reply, ExtractError> {
    let response = cx.get_any(url, &headers(cx)).await?;
    let status = response.status().as_u16();
    let Some(error) = response.status_error() else {
        let (url, body) = cx.read_text(response).await?;
        return Ok(Reply {
            url,
            status,
            refused: None,
            body,
        });
    };
    let url = response.url().clone();
    let body = match status {
        // Nothing in it would change the answer.
        429 => String::new(),
        _ => cx.read_refusal(response).await,
    };
    Ok(Reply {
        url,
        status,
        refused: Some(refusal(error.into(), &body, cx.patches())),
        body,
    })
}

fn headers(cx: &ExtractCx) -> Vec<(&str, &str)> {
    match cx.patches().str(ID, "user_agent", USER_AGENT) {
        "" => Vec::new(),
        agent => vec![("User-Agent", agent)],
    }
}

/// [`headers`] for what a post holds: its manifests, and the download itself.
fn media_headers(cx: &ExtractCx) -> impl Iterator<Item = (String, String)> {
    let headers = headers(cx).into_iter();
    headers.map(|(name, value)| (name.to_owned(), value.to_owned()))
}

/// Turns an error status into its own kind.
fn refusal(e: ExtractError, body: &str, patches: &PatchSet) -> ExtractError {
    if let Some(why) = explained(body) {
        return why;
    }
    match e.http_status() {
        Some(403) if body.contains(patches.str(ID, "blocked_text", BLOCKED_TEXT)) => {
            ExtractError::Refused("Reddit doesn't answer requests from this network".into())
        }
        Some(401 | 403) => ExtractError::LoginRequired,
        Some(404 | 410) => ExtractError::NotFound,
        Some(429) => ExtractError::RateLimited,
        _ => e,
    }
}

/// The reason in the body of a refused JSON request, e.g.
/// `{"reason": "private", "message": "Forbidden", "error": 403}`. These are
/// about the community the post is in.
fn explained(body: &str) -> Option<ExtractError> {
    let body: Value = serde_json::from_str(body).ok()?;
    let why = match body["reason"].as_str()? {
        "private" => "this community is private; only approved members can see its posts",
        "quarantined" => {
            "this community is quarantined; only signed-in users who agreed to see it can open its posts"
        }
        "banned" => "Reddit has banned this community",
        _ => return None,
    };
    Some(ExtractError::Refused(why.into()))
}

/// What every kind of post has in common.
#[derive(Debug)]
struct Post {
    id: String,
    title: String,
    author: Option<String>,
    timestamp: Option<i64>,
    thumbnails: Vec<Thumbnail>,
    /// The post's own page.
    page: Url,
    /// Made from another post, which holds the media.
    crosspost: bool,
}

impl Post {
    /// `id` is the post's, or the video's own when a post holds several.
    fn media(&self, id: &str, duration_secs: Option<f64>, formats: Vec<Format>) -> MediaInfo {
        MediaInfo {
            uploader: self.author.as_ref().map(|name| Author {
                name: format!("u/{name}"),
                id: Some(name.clone()),
                url: Url::parse(&format!("{WEB_BASE}/user/{name}/")).ok(),
            }),
            timestamp: self.timestamp,
            duration_ms: duration_secs
                .filter(|s| *s > 0.0)
                .map(|s| (s * 1000.0).round() as u64),
            thumbnails: self.thumbnails.clone(),
            ..new_media(ID, id, &self.title, self.page.clone(), formats)
        }
    }

    fn single(&self, duration_secs: Option<f64>, formats: Vec<Format>) -> Extraction {
        Extraction::Media(Box::new(self.media(&self.id, duration_secs, formats)))
    }

    /// A picture, named after the post: its own name is only an id.
    fn picture(&self, url: Url) -> Extraction {
        let ext = ext_from_url(&url).unwrap_or_else(|| "jpg".into());
        let name = title_from_text(&self.title, TITLE_CHARS).unwrap_or_else(|| self.id.clone());
        Extraction::File(Box::new(FileInfo::new(
            ID,
            format!("{name}.{ext}"),
            url,
            self.page.clone(),
        )))
    }

    /// Several items as a playlist; a lone one as what it is.
    fn items(&self, mut entries: Vec<PlaylistEntry>) -> Result<Extraction, ExtractError> {
        if entries.len() > 1 {
            return Ok(Extraction::Playlist(Playlist {
                extractor: ID.to_owned(),
                id: self.id.clone(),
                title: Some(self.title.clone()),
                webpage_url: self.page.clone(),
                entries,
                left_out: vec![],
            }));
        }
        match entries.pop() {
            Some(PlaylistEntry::Url { url }) => Ok(self.picture(url)),
            Some(PlaylistEntry::Media(info)) => Ok(Extraction::Media(info)),
            None => Err(ExtractError::NoMedia(self.page.clone())),
        }
    }

    /// The post is only a link: a file on Reddit, another post or another site.
    fn linked(&self, url: Url, patches: &PatchSet) -> Result<Extraction, ExtractError> {
        if host_matches(&url, "i.redd.it") || host_matches(&url, "preview.redd.it") {
            return Ok(self.picture(url));
        }
        if let Some(id) = hosted_video_id(&url) {
            let mut formats = manifests(&id, FormatKind::Muxed, patches);
            if self.crosspost {
                for format in &mut formats {
                    format.note = Some(ORIGINAL_HAS_FILES.into());
                }
            }
            return Ok(self.single(None, formats));
        }
        let on_reddit = ["reddit.com", "redd.it", "redditmedia.com"]
            .iter()
            .any(|h| host_matches(&url, h));
        match classify(&url) {
            // A text post links to itself.
            Some(Link::Post { id, .. }) if id == self.id => {
                Err(ExtractError::NoMedia(self.page.clone()))
            }
            Some(Link::Listing) => Err(ExtractError::NoMedia(self.page.clone())),
            None if on_reddit => Err(ExtractError::NoMedia(self.page.clone())),
            _ => Ok(Extraction::Redirect(url)),
        }
    }
}

/// The video id in a `v.redd.it/<id>/...` link.
fn hosted_video_id(url: &Url) -> Option<String> {
    if !host_matches(url, "v.redd.it") {
        return None;
    }
    let id = url.path_segments()?.find(|s| !s.is_empty())?;
    Some(id.to_owned())
}

/// The two manifests every hosted video has, at fixed paths. Both answer
/// without the signature Reddit's own links carry. They hold the same
/// encodings, or HLS a bigger one than DASH, so HLS comes first and the other
/// is only for a video without it.
fn manifests(video_id: &str, kind: FormatKind, patches: &PatchSet) -> Vec<Format> {
    let base = patches.str(ID, "video_base", VIDEO_BASE);
    let link = |file: &str| Url::parse(&format!("{base}/{video_id}/{file}")).ok();
    manifest_formats(link("HLSPlaylist.m3u8"), link("DASHPlaylist.mpd"), kind)
}

fn manifest_formats(hls: Option<Url>, dash: Option<Url>, kind: FormatKind) -> Vec<Format> {
    [("hls", hls, "m3u8"), ("dash", dash, "mpd")]
        .into_iter()
        .filter_map(|(id, url, ext)| {
            // The protocol comes from the extension.
            Some(Format {
                kind,
                ..new_format(id, url?, ext)
            })
        })
        .collect()
}

/// Reads a post from its embed page. No I/O.
///
/// The page describes the post in the `data` attribute of one element and
/// holds a player or the pictures. Unlike the JSON form it lists MP4 files
/// that carry the sound.
fn from_embed(page: &str, patches: &PatchSet) -> Result<Extraction, ExtractError> {
    let state = html::tags(page, "shreddit-screenview-data")
        .iter()
        .find_map(|t| serde_json::from_str::<Value>(t.attr("data")?).ok())
        .ok_or_else(|| ExtractError::parse(ID, "no post data on the embed page"))?;
    let data = &state["post"];
    // A post that can't be shown keeps its id but loses everything else.
    // Deleted, private and quarantined posts all look like this.
    let Some(kind) = text(&data["type"]) else {
        return Err(ExtractError::NotFound);
    };
    let id = text(&data["id"])
        .map(|id| id.trim_start_matches("t3_").to_owned())
        .ok_or_else(|| ExtractError::parse(ID, "embedded post has no id"))?;
    let permalink = html::tags(page, "shreddit-embed-copy-link-button")
        .iter()
        .find_map(|t| Url::parse(t.attr("permalink")?).ok())
        .or_else(|| Url::parse(&format!("{WEB_BASE}/comments/{id}/")).ok())
        .ok_or_else(|| ExtractError::parse(ID, "embedded post has no link"))?;
    let players = html::tags(page, "shreddit-player");
    let post = Post {
        title: heading(page).unwrap_or_else(|| format!("Reddit post {id}")),
        author: html::tags(page, "a")
            .iter()
            .find_map(|t| author_in(t.attr("href")?)),
        timestamp: data["created_timestamp"].as_i64().map(|ms| ms / 1000),
        thumbnails: players
            .iter()
            .filter_map(|p| Url::parse(p.attr("poster")?).ok())
            .map(new_thumbnail)
            .collect(),
        id,
        page: permalink,
        crosspost: kind == "crosspost",
    };

    let mut videos: Vec<_> = players
        .iter()
        .filter_map(|p| player_video(&post, p, patches))
        .collect();
    if videos.len() == 1 {
        // The only video goes by the post's id, as in the JSON form.
        videos[0].id = post.id.clone();
    }
    if !videos.is_empty() {
        return post.items(
            videos
                .into_iter()
                .map(|v| PlaylistEntry::Media(Box::new(v)))
                .collect(),
        );
    }
    if kind == "gallery" {
        return post.items(carousel_pictures(page, patches));
    }
    match link(&data["url"]) {
        Some(url) => post.linked(url, patches),
        None => Err(ExtractError::NoMedia(post.page)),
    }
}

/// The video of one player on an embed page.
fn player_video(post: &Post, player: &html::Tag, patches: &PatchSet) -> Option<MediaInfo> {
    let src = Url::parse(player.attr("src")?).ok()?;
    let id = hosted_video_id(&src)?;
    // Set on videos Reddit shows as GIFs, which have no sound.
    let kind = if player.attr("gif").is_some() {
        FormatKind::VideoOnly
    } else {
        FormatKind::Muxed
    };
    let packaged: Value = player
        .attr("packaged-media-json")
        .and_then(|json| serde_json::from_str(json).ok())
        .unwrap_or_default();
    let packaged = &packaged["playbackMp4s"];
    let mut files: Vec<Format> = Vec::new();
    for file in packaged["permutations"].as_array().into_iter().flatten() {
        let file = &file["source"];
        let Some(url) = link(&file["url"]) else {
            continue;
        };
        let height = small_number(&file["dimensions"]["height"]);
        let id = format!("mp4-{}", height.unwrap_or(0));
        if files.iter().any(|f| f.id == id) {
            continue;
        }
        files.push(Format {
            kind,
            width: small_number(&file["dimensions"]["width"]),
            height,
            tbr_kbps: small_number(&file["bitrateBps"]).map(|b| b / 1000),
            vcodec: text(&file["videoCodec"]).map(|c| c.to_ascii_lowercase()),
            ..new_format(id, url, "mp4")
        });
    }
    files.sort_by_key(|f| f.height);

    let mut formats = manifests(&id, kind, patches);
    // The player's own link, which is signed.
    if let Some(hls) = formats.iter_mut().find(|f| f.id == "hls") {
        hls.url = src;
    }
    formats.extend(files);
    Some(post.media(&id, packaged["duration"].as_f64(), formats))
}

/// The originals behind a gallery's pictures, in its order. The page shows
/// resized copies named `<title>-v0-<file>`.
fn carousel_pictures(page: &str, patches: &PatchSet) -> Vec<PlaylistEntry> {
    let Some(start) = page.find("<gallery-carousel") else {
        return Vec::new();
    };
    let end = page[start..]
        .find("</gallery-carousel")
        .map_or(page.len(), |len| start + len);
    let base = patches.str(ID, "image_base", IMAGE_BASE);
    let mut out = Vec::new();
    for tag in html::tags(&page[start..end], "img") {
        let original = tag
            .attr("src")
            .and_then(|src| Url::parse(src).ok())
            .filter(|url| host_matches(url, "preview.redd.it"))
            .and_then(|url| {
                let name = url.path().trim_start_matches('/');
                let name = name.rsplit_once("-v0-").map_or(name, |(_, file)| file);
                Url::parse(&format!("{base}/{name}")).ok()
            });
        if let Some(url) = original {
            let entry = PlaylistEntry::Url { url };
            if !out.contains(&entry) {
                out.push(entry);
            }
        }
    }
    out
}

/// The text of the page's first `<h1>`: the post's title.
fn heading(page: &str) -> Option<String> {
    let open = page.find("<h1")?;
    let start = open + page[open..].find('>')? + 1;
    let end = start + page[start..].find("</h1")?;
    let title = html::unescape(page[start..end].trim()).trim().to_owned();
    (!title.is_empty()).then_some(title)
}

/// The user name in a link to a profile.
fn author_in(href: &str) -> Option<String> {
    let url = Url::parse(href).ok()?;
    if !host_matches(&url, "reddit.com") {
        return None;
    }
    let parts: Vec<&str> = url.path_segments()?.filter(|s| !s.is_empty()).collect();
    match parts.as_slice() {
        ["user", name] => Some((*name).to_owned()),
        _ => None,
    }
}

/// Reads a post from the JSON form of its page. No I/O.
fn from_json(json: &Value, patches: &PatchSet) -> Result<Extraction, ExtractError> {
    let data = &json[0]["data"]["children"][0]["data"];
    if !data.is_object() {
        return Err(ExtractError::parse(ID, "no post in the reply"));
    }
    // A crosspost keeps its media in the post it was made from.
    let source = match &data["crosspost_parent_list"][0] {
        parent if parent.is_object() => parent,
        _ => data,
    };
    if [data, source]
        .iter()
        .any(|p| !p["removed_by_category"].is_null())
    {
        return Err(ExtractError::NotFound);
    }
    let id = text(&data["id"]).ok_or_else(|| ExtractError::parse(ID, "post has no id"))?;
    let page = text(&data["permalink"])
        .and_then(|path| Url::parse(WEB_BASE).ok()?.join(&path).ok())
        .or_else(|| Url::parse(&format!("{WEB_BASE}/comments/{id}/")).ok())
        .ok_or_else(|| ExtractError::parse(ID, "post has no link"))?;
    let post = Post {
        title: text(&data["title"]).unwrap_or_else(|| format!("Reddit post {id}")),
        author: text(&data["author"]).filter(|a| a != "[deleted]"),
        timestamp: data["created_utc"].as_f64().map(|t| t as i64),
        thumbnails: thumbnails(&source["preview"]["images"][0]),
        id,
        page,
        crosspost: !std::ptr::eq(source, data),
    };

    if let Some(video) = ["secure_media", "media"]
        .iter()
        .map(|k| &source[*k]["reddit_video"])
        .find(|v| v.is_object())
    {
        let formats = video_formats(video);
        if formats.is_empty() {
            return Err(ExtractError::parse(ID, "hosted video without links"));
        }
        return Ok(post.single(video["duration"].as_f64(), formats));
    }

    let items = &source["media_metadata"];
    if source["is_gallery"].as_bool() == Some(true) {
        let ids = source["gallery_data"]["items"].as_array();
        let entries = ids
            .into_iter()
            .flatten()
            .filter_map(|i| i["media_id"].as_str())
            .filter_map(|id| item(&post, id, &items[id], patches))
            .collect();
        return post.items(entries);
    }

    let target = link(&source["url_overridden_by_dest"]).or_else(|| link(&source["url"]));
    if let Some(preview) = silent_preview(source, target.as_ref()) {
        return Ok(preview_video(&post, preview));
    }
    // Media placed in the text of a text post.
    if source["is_self"].as_bool() == Some(true)
        && let Some(items) = items.as_object()
    {
        let entries: Vec<_> = items
            .iter()
            .filter_map(|(id, v)| item(&post, id, v, patches))
            .collect();
        return post.items(entries);
    }
    match target {
        Some(url) => post.linked(url, patches),
        None => Err(ExtractError::NoMedia(post.page)),
    }
}

/// Formats of a `reddit_video` object, worst to best.
fn video_formats(video: &Value) -> Vec<Format> {
    let silent =
        video["is_gif"].as_bool() == Some(true) || video["has_audio"].as_bool() == Some(false);
    let size = small_number(&video["width"]).zip(small_number(&video["height"]));
    let mut out = Vec::new();
    if let Some(url) = link(&video["fallback_url"]) {
        let height = size.map_or(0, |s| s.1);
        out.push(Format {
            // Never has a sound track, whatever the post has.
            kind: FormatKind::VideoOnly,
            width: size.map(|s| s.0),
            height: size.map(|s| s.1),
            tbr_kbps: small_number(&video["bitrate_kbps"]),
            vcodec: Some("h264".into()),
            note: (!silent).then(|| "without sound".into()),
            ..new_format(format!("fallback-{height}"), url, "mp4")
        });
    }
    let kind = if silent {
        FormatKind::VideoOnly
    } else {
        FormatKind::Muxed
    };
    out.extend(manifest_formats(
        link(&video["hls_url"]),
        link(&video["dash_url"]),
        kind,
    ));
    out
}

/// One item of a gallery, or of the media in a text post.
fn item(post: &Post, id: &str, item: &Value, patches: &PatchSet) -> Option<PlaylistEntry> {
    if item["status"].as_str().is_some_and(|s| s != "valid") {
        return None;
    }
    if item["e"].as_str() == Some("RedditVideo") {
        let kind = if item["isGif"].as_bool() == Some(true) {
            FormatKind::VideoOnly
        } else {
            FormatKind::Muxed
        };
        let formats = manifest_formats(link(&item["hlsUrl"]), link(&item["dashUrl"]), kind);
        return (!formats.is_empty())
            .then(|| PlaylistEntry::Media(Box::new(post.media(id, None, formats))));
    }
    // The type names the original file; the links listed are resized copies.
    let ext = match item["m"].as_str() {
        Some("image/jpg" | "image/jpeg") => Some("jpg"),
        Some("image/png") => Some("png"),
        Some("image/gif") => Some("gif"),
        Some("image/webp") => Some("webp"),
        _ => None,
    };
    let base = patches.str(ID, "image_base", IMAGE_BASE);
    ext.and_then(|ext| Url::parse(&format!("{base}/{id}.{ext}")).ok())
        .or_else(|| link(&item["s"]["gif"]))
        .or_else(|| link(&item["s"]["u"]))
        .map(|url| PlaylistEntry::Url { url })
}

/// The MP4 Reddit made of a linked GIF. Posts linking to a video site have
/// one too, but there the site's own video is the better one.
fn silent_preview<'a>(post: &'a Value, target: Option<&Url>) -> Option<&'a Value> {
    let preview = &post["preview"]["reddit_video_preview"];
    let from_video_site = post["post_hint"].as_str() == Some("rich:video")
        || ["secure_media", "media"]
            .iter()
            .any(|k| post[*k]["oembed"].is_object());
    let is_file = target
        .and_then(ext_from_url)
        .is_some_and(|ext| is_media_ext(&ext));
    (link(&preview["fallback_url"]).is_some() && !from_video_site && !is_file).then_some(preview)
}

fn preview_video(post: &Post, preview: &Value) -> Extraction {
    let mut formats = video_formats(preview);
    formats.retain(|f| f.id.starts_with("fallback"));
    for f in &mut formats {
        f.note = None;
    }
    post.single(preview["duration"].as_f64(), formats)
}

/// The original first, then its smaller copies.
fn thumbnails(image: &Value) -> Vec<Thumbnail> {
    std::iter::once(&image["source"])
        .chain(image["resolutions"].as_array().into_iter().flatten())
        .filter_map(|t| {
            Some(Thumbnail {
                url: link(&t["url"])?,
                width: small_number(&t["width"]),
                height: small_number(&t["height"]),
            })
        })
        .collect()
}

/// An http(s) link. `raw_json=1` asks for links without HTML escapes, but
/// not every field honours it.
fn link(v: &Value) -> Option<Url> {
    let url = Url::parse(&html::unescape(v.as_str()?)).ok()?;
    matches!(url.scheme(), "http" | "https").then_some(url)
}

#[cfg(test)]
mod tests {
    use super::*;
    use allmedia_extract::types::Protocol;

    fn url(s: &str) -> Url {
        Url::parse(s).expect("url")
    }

    #[test]
    fn links() {
        let post = |community: Option<&str>| {
            Some(Link::Post {
                community: community.map(str::to_owned),
                id: "1abc23".into(),
            })
        };
        let video = || Some(Link::Video("vid0example1".into()));
        let listing = || Some(Link::Listing);
        for (link, want) in [
            (
                "https://www.reddit.com/r/aww/comments/1abc23/a_slug/",
                post(Some("r/aww")),
            ),
            (
                "https://old.reddit.com/r/aww/comments/1abc23",
                post(Some("r/aww")),
            ),
            (
                "https://new.reddit.com/r/aww/comments/1ABC23/a/kd9x/?context=3",
                post(Some("r/aww")),
            ),
            (
                "https://np.reddit.com/r/aww/comments/1abc23/",
                post(Some("r/aww")),
            ),
            (
                "https://reddit.com/user/some-one/comments/1abc23/a_slug",
                post(Some("user/some-one")),
            ),
            (
                "https://www.reddit.com/u/some_one/comments/1abc23",
                post(Some("user/some_one")),
            ),
            ("https://www.reddit.com/comments/1abc23", post(None)),
            ("https://www.reddit.com/gallery/1abc23", post(None)),
            ("https://redd.it/1abc23", post(None)),
            ("https://www.reddit.com/video/vid0example1", video()),
            ("https://v.redd.it/vid0example1", video()),
            ("https://v.redd.it/vid0example1/", video()),
            (
                "https://www.reddit.com/r/aww/s/AbCdEf1234",
                Some(Link::Share),
            ),
            ("https://www.reddit.com/", listing()),
            ("https://www.reddit.com/top/?t=all", listing()),
            ("https://www.reddit.com/search/?q=otters", listing()),
            ("https://www.reddit.com/r/popular/", listing()),
            ("https://www.reddit.com/r/aww", listing()),
            ("https://old.reddit.com/r/aww+pics/", listing()),
            ("https://www.reddit.com/r/aww/top/?t=all", listing()),
            ("https://www.reddit.com/user/some_one", listing()),
            ("https://www.reddit.com/u/some-one/submitted/", listing()),
            ("https://www.reddit.com/user/some_one/m/animals/", listing()),
            // Pages that list no posts.
            ("https://www.reddit.com/r/aww/comments/", None),
            ("https://www.reddit.com/r/aww/wiki/index", None),
            ("https://www.reddit.com/login/", None),
            // Files, which need no extractor.
            ("https://i.redd.it/abc123.jpg", None),
            ("https://preview.redd.it/abc123.jpg?width=640", None),
            ("https://v.redd.it/vid0example1/DASH_720.mp4", None),
            // Other sites.
            ("https://reddit.com.example/r/aww/comments/1abc23", None),
            ("https://notredd.it/1abc23", None),
        ] {
            assert_eq!(classify(&url(link)), want, "{link}");
        }
    }

    fn parse(json: &str) -> Result<Extraction, ExtractError> {
        let json = serde_json::from_str(json).expect("json");
        from_json(&json, &PatchSet::new())
    }

    fn media(extraction: Extraction) -> MediaInfo {
        match extraction {
            Extraction::Media(info) => *info,
            other => panic!("expected media: {other:?}"),
        }
    }

    /// A reply holding one post with these fields.
    fn reply(fields: &str) -> String {
        format!(
            r#"[{{"kind":"Listing","data":{{"children":[{{"kind":"t3","data":{{
                "id":"1abc23","title":"A post","permalink":"/r/aww/comments/1abc23/a_post/",
                {fields}}}}}]}}}}]"#
        )
    }

    fn ids(info: &MediaInfo) -> Vec<&str> {
        info.formats.iter().map(|f| f.id.as_str()).collect()
    }

    #[test]
    fn hosted_video() {
        let info = media(parse(include_str!("../tests/fixtures/reddit-video.json")).expect("post"));
        assert_eq!(info.id, "1abc23");
        assert_eq!(info.title, "Otter & friends learn to swim");
        assert_eq!(
            info.webpage_url.as_str(),
            "https://www.reddit.com/r/aww/comments/1abc23/otter_friends_learn_to_swim/"
        );
        assert_eq!(
            info.uploader.as_ref().expect("author").name,
            "u/sample_user"
        );
        assert_eq!(info.timestamp, Some(1_700_000_000));
        assert_eq!(info.duration_ms, Some(21_000));
        assert_eq!(info.best_thumbnail().expect("thumbnail").width, Some(1080));

        assert_eq!(ids(&info), ["fallback-1920", "hls", "dash"]);
        let fallback = &info.formats[0];
        // The post has sound, and this file does not carry it.
        assert_eq!(fallback.kind, FormatKind::VideoOnly);
        assert_eq!(fallback.protocol, Protocol::Http);
        assert_eq!(fallback.note.as_deref(), Some("without sound"));
        assert_eq!((fallback.width, fallback.height), (Some(1080), Some(1920)));
        assert_eq!(info.formats[1].protocol, Protocol::Hls);
        assert_eq!(info.formats[1].kind, FormatKind::Muxed);
        assert_eq!(info.formats[2].protocol, Protocol::Dash);
        assert_eq!(info.formats[2].kind, FormatKind::Muxed);
        // Links arrive escaped now and then.
        assert_eq!(
            info.formats[2].url.as_str(),
            "https://v.redd.it/vid0example1/DASHPlaylist.mpd?a=1&v=1"
        );
    }

    #[test]
    fn gif_loses_nothing_without_sound() {
        let info = media(parse(include_str!("../tests/fixtures/reddit-gif.json")).expect("post"));
        assert_eq!(ids(&info), ["fallback-480", "hls", "dash"]);
        assert!(info.formats.iter().all(|f| f.kind == FormatKind::VideoOnly));
        assert!(info.formats.iter().all(|f| f.note.is_none()));
    }

    #[test]
    fn crosspost_uses_the_original_post() {
        let info =
            media(parse(include_str!("../tests/fixtures/reddit-crosspost.json")).expect("post"));
        // The title and author are of the post the user asked for.
        assert_eq!(info.id, "1cross1");
        assert_eq!(info.title, "Look at this");
        assert_eq!(
            info.uploader.as_ref().expect("author").name,
            "u/second_user"
        );
        assert_eq!(ids(&info), ["fallback-720", "hls", "dash"]);
        assert_eq!(info.thumbnails.len(), 1);

        // Where the original only names the video, the note says where the
        // files are.
        let json = reply(r#""crosspost_parent_list":[{"url":"https://v.redd.it/vid0example1"}]"#);
        let info = media(parse(&json).expect("post"));
        assert_eq!(ids(&info), ["hls", "dash"]);
        let noted = |f: &Format| f.note.as_deref() == Some(ORIGINAL_HAS_FILES);
        assert!(info.formats.iter().all(noted), "{:?}", info.formats);
    }

    #[test]
    fn gallery_keeps_its_order() {
        let list = match parse(include_str!("../tests/fixtures/reddit-gallery.json")) {
            Ok(Extraction::Playlist(list)) => list,
            other => panic!("expected a playlist: {other:?}"),
        };
        assert_eq!(list.id, "1gall01");
        assert_eq!(list.title.as_deref(), Some("Three pictures and a clip"));
        let picture = |s: &str| PlaylistEntry::Url { url: url(s) };
        // One picture failed to process and is left out.
        assert_eq!(list.entries.len(), 4);
        assert_eq!(list.entries[0], picture("https://i.redd.it/zpicture1.jpg"));
        assert_eq!(list.entries[1], picture("https://i.redd.it/apicture2.png"));
        assert_eq!(list.entries[2], picture("https://i.redd.it/mpicture3.gif"));
        let PlaylistEntry::Media(clip) = &list.entries[3] else {
            panic!("expected a video: {:?}", list.entries[3]);
        };
        assert_eq!(clip.id, "bclip4");
        assert_eq!(ids(clip), ["hls", "dash"]);
    }

    #[test]
    fn single_picture() {
        let Ok(Extraction::File(file)) =
            parse(include_str!("../tests/fixtures/reddit-picture.json"))
        else {
            panic!("expected a file");
        };
        assert_eq!(file.name, "Sunrise over the lagoon.jpeg");
        assert_eq!(file.url.as_str(), "https://i.redd.it/pic0example1.jpeg");
        assert_eq!(file.webpage_url.path(), "/r/aww/comments/1pict01/sunrise/");
    }

    #[test]
    fn link_posts_go_to_the_other_site() {
        let Ok(Extraction::Redirect(to)) =
            parse(include_str!("../tests/fixtures/reddit-link.json"))
        else {
            panic!("expected a redirect");
        };
        // Although Reddit offers a silent preview of it.
        assert_eq!(to.as_str(), "https://videos.example/watch?v=1&t=5");
    }

    #[test]
    fn linked_gif_uses_the_preview_video() {
        let json = reply(
            r#""post_hint":"link","url":"https://gifs.example/abc.gifv",
            "preview":{"reddit_video_preview":{"fallback_url":
            "https://v.redd.it/prev0example/DASH_480.mp4","height":480,"width":600,
            "duration":4,"dash_url":"https://v.redd.it/prev0example/DASHPlaylist.mpd"}}"#,
        );
        let info = media(parse(&json).expect("post"));
        assert_eq!(ids(&info), ["fallback-480"]);
        assert_eq!(info.formats[0].kind, FormatKind::VideoOnly);
        assert_eq!(info.formats[0].protocol, Protocol::Http);
        assert_eq!(info.duration_ms, Some(4_000));
    }

    #[test]
    fn posts_without_media() {
        let own = r#""is_self":true,"url":"https://www.reddit.com/r/aww/comments/1abc23/a_post/""#;
        assert!(matches!(parse(&reply(own)), Err(ExtractError::NoMedia(_))));
        // Another post is worth following; the post itself never is.
        let other = r#""url":"https://www.reddit.com/r/aww/comments/1other1/x/""#;
        assert!(matches!(parse(&reply(other)), Ok(Extraction::Redirect(_))));
        let listing = r#""url":"https://www.reddit.com/r/aww/""#;
        assert!(matches!(
            parse(&reply(listing)),
            Err(ExtractError::NoMedia(_))
        ));
    }

    #[test]
    fn json_failures() {
        assert!(matches!(
            parse(include_str!("../tests/fixtures/reddit-removed.json")),
            Err(ExtractError::NotFound)
        ));
        for odd in ["{}", "[]", r#"[{"data":{"children":[]}}]"#] {
            assert!(
                matches!(parse(odd), Err(ExtractError::Parse { .. })),
                "{odd}"
            );
        }
    }

    const EMBED_VIDEO: &str = include_str!("../tests/fixtures/reddit-embed-video.html");

    fn embed(page: &str) -> Result<Extraction, ExtractError> {
        from_embed(page, &PatchSet::new())
    }

    #[test]
    fn embedded_video_has_files_with_sound() {
        let info = media(embed(EMBED_VIDEO).expect("post"));
        assert_eq!(info.id, "1abc23");
        assert_eq!(info.title, "Otter & friends learn to swim");
        assert_eq!(
            info.uploader.as_ref().expect("author").name,
            "u/sample_user"
        );
        assert_eq!(info.timestamp, Some(1_700_000_000));
        assert_eq!(info.duration_ms, Some(21_000));
        assert_eq!(
            info.webpage_url.path(),
            "/r/aww/comments/1abc23/otter_friends_learn_to_swim/"
        );
        assert_eq!(info.thumbnails.len(), 1);
        // Sorted by height, whatever the page's order.
        assert_eq!(
            ids(&info),
            ["hls", "dash", "mp4-480", "mp4-854", "mp4-1280"]
        );
        assert!(info.formats.iter().all(|f| f.kind == FormatKind::Muxed));
        let best = &info.formats[4];
        assert_eq!((best.width, best.height), (Some(720), Some(1280)));
        assert_eq!(best.tbr_kbps, Some(4_300));
        assert_eq!(best.url.host_str(), Some("packaged-media.redd.it"));
        assert_eq!(info.formats[0].url.query(), Some("f=sd&v=1&a=1"));
        assert_eq!(
            info.formats[1].url.as_str(),
            "https://v.redd.it/vid0example1/DASHPlaylist.mpd"
        );
    }

    #[test]
    fn embedded_gif_has_no_sound() {
        let page = EMBED_VIDEO.replace(" autoplay ", " autoplay gif ");
        let info = media(embed(&page).expect("post"));
        assert!(info.formats.iter().all(|f| f.kind == FormatKind::VideoOnly));
    }

    #[test]
    fn embedded_gallery() {
        let list = match embed(include_str!("../tests/fixtures/reddit-embed-gallery.html")) {
            Ok(Extraction::Playlist(list)) => list,
            other => panic!("expected a playlist: {other:?}"),
        };
        let originals = [
            "https://i.redd.it/zpicture1.jpg",
            "https://i.redd.it/apicture2.png",
        ];
        assert_eq!(
            list.entries,
            originals.map(|s| PlaylistEntry::Url { url: url(s) })
        );
    }

    /// The embed page of a post without a player that links to `target`.
    fn embed_link(target: &str) -> String {
        let end = EMBED_VIDEO.find("<shreddit-player").expect("player");
        EMBED_VIDEO[..end].replace("https://v.redd.it/vid0example1", target)
    }

    #[test]
    fn embedded_links() {
        let info = media(embed(&embed_link("https://v.redd.it/vid0example2")).expect("post"));
        assert_eq!(ids(&info), ["hls", "dash"]);
        assert_eq!(info.formats[0].url.path(), "/vid0example2/HLSPlaylist.m3u8");
        // Not a crosspost, so there is no other post to point to.
        assert!(info.formats.iter().all(|f| f.note.is_none()));

        let Ok(Extraction::File(file)) = embed(&embed_link("https://i.redd.it/pic0.png")) else {
            panic!("expected a file");
        };
        assert_eq!(file.name, "Otter & friends learn to swim.png");

        assert!(matches!(
            embed(&embed_link("https://videos.example/1")),
            Ok(Extraction::Redirect(to)) if to.as_str() == "https://videos.example/1"
        ));
        assert!(matches!(
            embed(&embed_link(
                "https://www.reddit.com/r/aww/comments/1abc23/x/"
            )),
            Err(ExtractError::NoMedia(_))
        ));
    }

    /// A crosspost shows no player, only the video's link.
    #[test]
    fn embedded_crosspost_points_to_the_original() {
        let page = include_str!("../tests/fixtures/reddit-embed-crosspost.html");
        let info = media(embed(page).expect("post"));
        // The title and author are of the post the user asked for.
        assert_eq!(info.id, "1cross1");
        assert_eq!(info.title, "Look at this");
        let author = info.uploader.as_ref().expect("author");
        assert_eq!(author.name, "u/second_user");
        assert_eq!(
            info.webpage_url.path(),
            "/r/otters/comments/1cross1/look_at_this/"
        );
        assert_eq!(ids(&info), ["hls", "dash"]);
        for format in &info.formats {
            assert_eq!(
                format.note.as_deref(),
                Some(ORIGINAL_HAS_FILES),
                "{}",
                format.id
            );
        }

        // The media of any other kind is all there, so nothing is noted.
        let picture = page.replace(
            "https://v.redd.it/vid0example1",
            "https://i.redd.it/pic0.png",
        );
        assert!(matches!(embed(&picture), Ok(Extraction::File(_))));
        let elsewhere = page.replace("https://v.redd.it/vid0example1", "https://videos.example/1");
        assert!(matches!(embed(&elsewhere), Ok(Extraction::Redirect(_))));
    }

    #[test]
    fn embed_failures() {
        assert!(matches!(
            embed(include_str!("../tests/fixtures/reddit-embed-gone.html")),
            Err(ExtractError::NotFound)
        ));
        assert!(matches!(
            embed("<html><h1>Page not found</h1></html>"),
            Err(ExtractError::Parse { .. })
        ));
    }

    #[test]
    fn refusals() {
        let refused = |status, body: &str| {
            let error = allmedia_net::NetError::Status {
                status,
                url: url("https://www.reddit.com/comments/1abc23/.json"),
            };
            refusal(error.into(), body, &PatchSet::new())
        };
        use allmedia_net::StatusCode as S;
        assert!(matches!(
            refused(S::FORBIDDEN, ""),
            ExtractError::LoginRequired
        ));
        assert!(matches!(refused(S::GONE, ""), ExtractError::NotFound));
        assert!(matches!(
            refused(S::TOO_MANY_REQUESTS, ""),
            ExtractError::RateLimited
        ));
        let got = refused(S::INTERNAL_SERVER_ERROR, "");
        assert_eq!(got.http_status(), Some(500));

        for (status, body, reason) in [
            (
                S::FORBIDDEN,
                r#"{"reason":"private","message":"Forbidden","error":403}"#,
                "private",
            ),
            (
                S::FORBIDDEN,
                r#"{"reason":"quarantined","error":403}"#,
                "quarantined",
            ),
            (S::NOT_FOUND, r#"{"reason":"banned","error":404}"#, "banned"),
            (
                S::FORBIDDEN,
                "<p>You've been blocked by network security.</p>",
                "this network",
            ),
        ] {
            let got = refused(status, body);
            assert!(
                matches!(&got, ExtractError::Refused(why) if why.contains(reason)),
                "{body}: {got:?}"
            );
        }
    }
}
