//! Reddit posts (reddit.com, redd.it, v.redd.it). See `docs/extractors/reddit.md`.

use allmedia_extract::{
    BoxFuture, ExtractCx, ExtractError, Extraction, Extractor, PatchSet, Url, host_matches, html,
    types::{Author, FileInfo, Format, FormatKind, MediaInfo, Playlist, PlaylistEntry, Thumbnail},
    util::{ext_from_url, is_media_ext, new_format, new_media, title_from_text},
};
use serde_json::Value;

const ID: &str = "reddit";

/// Defaults for values kept in the [`PatchSet`].
const WEB_BASE: &str = "https://www.reddit.com";
const VIDEO_BASE: &str = "https://v.redd.it";
const IMAGE_BASE: &str = "https://i.redd.it";

/// Longest file name (without extension) made from a post title.
const NAME_CHARS: usize = 80;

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
        _cx: &'a ExtractCx,
        url: &'a Url,
    ) -> BoxFuture<'a, Result<Extraction, ExtractError>> {
        Box::pin(async move { Err(ExtractError::Unsupported(url.clone())) })
    }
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
        let name = title_from_text(&self.title, NAME_CHARS).unwrap_or_else(|| self.id.clone());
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
            return Ok(self.single(None, manifests(&id, FormatKind::Muxed, patches)));
        }
        let on_reddit = ["reddit.com", "redd.it", "redditmedia.com"]
            .iter()
            .any(|h| host_matches(&url, h));
        match classify(&url) {
            // A text post links to itself.
            Some(Link::Post { id, .. }) if id == self.id => {
                Err(ExtractError::NoMedia(self.page.clone()))
            }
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
/// without the signature Reddit's own links carry.
fn manifests(video_id: &str, kind: FormatKind, patches: &PatchSet) -> Vec<Format> {
    let base = patches.str(ID, "video_base", VIDEO_BASE);
    let link = |file: &str| Url::parse(&format!("{base}/{video_id}/{file}")).ok();
    manifest_formats(
        link("HLSPlaylist.m3u8"),
        link("DASHPlaylist.mpd"),
        kind,
        None,
    )
}

fn manifest_formats(
    hls: Option<Url>,
    dash: Option<Url>,
    kind: FormatKind,
    size: Option<(u32, u32)>,
) -> Vec<Format> {
    [("hls", hls, "m3u8"), ("dash", dash, "mpd")]
        .into_iter()
        .filter_map(|(id, url, ext)| {
            Some(Format {
                kind,
                width: size.map(|s| s.0),
                height: size.map(|s| s.1),
                // The protocol comes from the manifest's extension; what
                // it holds is MP4.
                ext: "mp4".into(),
                ..new_format(id, url?, ext)
            })
        })
        .collect()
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
    let size = dimension(&video["width"]).zip(dimension(&video["height"]));
    let mut out = Vec::new();
    if let Some(url) = link(&video["fallback_url"]) {
        let height = size.map_or(0, |s| s.1);
        out.push(Format {
            // Never has a sound track, whatever the post has.
            kind: FormatKind::VideoOnly,
            width: size.map(|s| s.0),
            height: size.map(|s| s.1),
            tbr_kbps: dimension(&video["bitrate_kbps"]),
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
        size,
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
        let size = dimension(&item["x"]).zip(dimension(&item["y"]));
        let formats = manifest_formats(link(&item["hlsUrl"]), link(&item["dashUrl"]), kind, size);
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
                width: dimension(&t["width"]),
                height: dimension(&t["height"]),
            })
        })
        .collect()
}

fn dimension(v: &Value) -> Option<u32> {
    v.as_u64().and_then(|n| u32::try_from(n).ok())
}

fn text(v: &Value) -> Option<String> {
    let s = v.as_str()?.trim();
    (!s.is_empty()).then(|| s.to_owned())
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
            // Listings.
            ("https://www.reddit.com/", None),
            ("https://www.reddit.com/r/aww", None),
            ("https://www.reddit.com/r/aww/top/?t=all", None),
            ("https://www.reddit.com/r/aww/comments/", None),
            ("https://www.reddit.com/user/some_one", None),
            ("https://www.reddit.com/user/some_one/submitted/", None),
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
}
