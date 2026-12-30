//! TikTok videos. See `docs/extractors/tiktok.md`.

use allmedia_extract::{
    BoxFuture, ExtractCx, ExtractError, Extraction, Extractor, PatchSet, Url, host_matches, html,
    types::{Author, Format, FormatKind, MediaInfo},
    util::{
        TITLE_CHARS, cookies_set_by, ext_from_mime, ext_from_url, link, new_format, new_media,
        new_thumbnail, number, query_value, small_number, text, title_from_text,
    },
};
use serde_json::Value;

use crate::{frame::Looks, names::tiktok as name};

const ID: &str = "tiktok";

/// Defaults for values kept in the [`PatchSet`].
const STATE_SCRIPT_ID: &str = "__UNIVERSAL_DATA_FOR_REHYDRATION__";
const DETAIL_KEY: &str = "webapp.video-detail";
const REFERER: &str = "https://www.tiktok.com/";

/// The id of the post's sound.
const SOUND: &str = "sound";

/// What [`ExtractError::NotSupported`] calls the pages that are no video.
const PHOTO_POSTS: &str = "TikTok photo posts";
const PROFILES: &str = "TikTok profiles; open a video and copy its link";
const TAGS: &str = "TikTok tag pages; open a video and copy its link";
const MUSIC: &str = "TikTok music pages; open a video and copy its link";
const SEARCHES: &str = "TikTok search pages; open a video and copy its link";
const LIVE_ROOMS: &str = "TikTok live rooms";

/// TikTok videos, short links and embeds.
#[derive(Debug, Clone, Copy, Default)]
pub struct TikTok;

/// What a TikTok link points at.
#[derive(Debug, PartialEq, Eq)]
enum Link {
    /// A video page we can fetch as it is (including short links, which
    /// redirect to one).
    Page,
    /// An embed or old-style link: fetch the video page for this id instead.
    VideoId(String),
    /// A page we know but can't download from, and what it is called.
    NoVideo(&'static str),
}

fn classify(url: &Url) -> Option<Link> {
    if !host_matches(url, "tiktok.com") {
        return None;
    }
    let host = url.host_str()?.to_ascii_lowercase();
    let parts: Vec<&str> = url.path_segments()?.filter(|s| !s.is_empty()).collect();
    if matches!(host.as_str(), "vm.tiktok.com" | "vt.tiktok.com") {
        return (parts.len() == 1).then_some(Link::Page);
    }
    let is_id = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    // Help, sellers, news and developers have subdomains with pages of the
    // same names.
    let is_site = matches!(
        host.as_str(),
        "tiktok.com" | "www.tiktok.com" | "m.tiktok.com"
    );
    match parts.as_slice() {
        [user, "video", id] if user.starts_with('@') && is_id(id) => Some(Link::Page),
        [user, "photo", id] if user.starts_with('@') && is_id(id) => {
            Some(Link::NoVideo(PHOTO_POSTS))
        }
        [user] if is_handle(user) => Some(Link::NoVideo(PROFILES)),
        [user, "live"] if is_site && is_handle(user) => Some(Link::NoVideo(LIVE_ROOMS)),
        // The overview of live rooms, and how the app shares one. Below the
        // overview are pages for creators.
        ["live"] | ["share", "live", _] if is_site => Some(Link::NoVideo(LIVE_ROOMS)),
        ["tag", _name, ..] if is_site => Some(Link::NoVideo(TAGS)),
        ["music", _name, ..] if is_site => Some(Link::NoVideo(MUSIC)),
        ["search", ..] if is_site => Some(Link::NoVideo(SEARCHES)),
        ["t", _code] => Some(Link::Page),
        ["embed", "v2", id] | ["embed", id] if is_id(id) => Some(Link::VideoId((*id).to_owned())),
        ["v", file] => {
            let id = file.strip_suffix(".html").unwrap_or(file);
            is_id(id).then(|| Link::VideoId(id.to_owned()))
        }
        _ => None,
    }
}

/// `@name` as the site writes accounts: letters, digits, `_` and `.`.
fn is_handle(s: &str) -> bool {
    s.strip_prefix('@').is_some_and(|name| {
        !name.is_empty()
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.'))
    })
}

/// Why the page a request ended up on is not a video, if its address says
/// so. Short links lead to all kinds of pages.
fn not_a_video(landed: &Url) -> Option<ExtractError> {
    match landed.path() {
        "/login" => return Some(ExtractError::LoginRequired),
        // Where the site sends a short link that leads nowhere (any more).
        "/" => return Some(ExtractError::NotFound),
        _ => {}
    }
    match classify(landed)? {
        Link::NoVideo(what) => Some(ExtractError::NotSupported(what)),
        Link::Page | Link::VideoId(_) => None,
    }
}

fn video_page(id: &str) -> Option<Url> {
    Url::parse(&format!("https://www.tiktok.com/@/video/{id}")).ok()
}

impl Extractor for TikTok {
    fn id(&self) -> &'static str {
        ID
    }

    fn matches(&self, url: &Url) -> bool {
        classify(url).is_some()
    }

    fn refuses(&self, url: &Url) -> bool {
        matches!(classify(url), Some(Link::NoVideo(_)))
    }

    fn extract<'a>(
        &'a self,
        cx: &'a ExtractCx,
        url: &'a Url,
    ) -> BoxFuture<'a, Result<Extraction, ExtractError>> {
        Box::pin(async move {
            let page = match classify(url) {
                Some(Link::Page) => url.clone(),
                Some(Link::VideoId(id)) => {
                    video_page(&id).ok_or_else(|| ExtractError::Unsupported(url.clone()))?
                }
                Some(Link::NoVideo(what)) => return Err(ExtractError::NotSupported(what)),
                None => return Err(ExtractError::Unsupported(url.clone())),
            };
            let response = cx.get(&page, &[]).await?;
            let cookies = cookies_set_by(response.headers());
            let (final_url, body) = cx.read_text(response).await?;
            if let Some(error) = not_a_video(&final_url) {
                return Err(error);
            }
            let mut info = from_page(&final_url, &body, cookies.as_deref(), cx.patches())?;
            name_the_sound(cx, &mut info).await;
            Ok(Extraction::Media(Box::new(info)))
        })
    }
}

/// Why the page shows no video, from the `statusCode` of the video detail.
/// The names on the right are the ones TikTok's own web app gives the codes.
fn refusal(status: u64) -> ExtractError {
    match status {
        10202 // UserNotExist
        | 10204 // VideoNotExist
        | 10217 // VideoFirstReviewUnshelve
        | 10220 // VideoUnshelveByMusic
        | 10221 // UserBan
        | 10241 // VideoDeleted
        | 10246 // StoryUnavailable
        => ExtractError::NotFound,
        10102 // UserNotLogin
        | 10213 // VideoLowAgeM
        | 10214 // VideoLowAgeT
        | 10216 // VideoPrivateByUser
        | 10222 // UserPrivate
        | 10240 // VideoFriendsOnly
        | 203005 // VideoSubscribersOnly
        => ExtractError::LoginRequired,
        10231 // VideoGeofenceBlock
        | 203007 // VideoStateFencing
        => ExtractError::GeoBlocked,
        10239 // VideoPhoto
        => ExtractError::NotSupported(PHOTO_POSTS),
        _ => ExtractError::Refused(format!("TikTok answered with status {status}")),
    }
}

/// Reads the video from a fetched page. No I/O. `cookies` are the ones the
/// page response set; the file links only work with them.
fn from_page(
    page_url: &Url,
    page: &str,
    cookies: Option<&str>,
    patches: &PatchSet,
) -> Result<MediaInfo, ExtractError> {
    let script_id = patches.str(ID, name::state_script_id, STATE_SCRIPT_ID);
    let state = html::script_by_id(page, script_id)
        .ok_or_else(|| ExtractError::parse(ID, "no page state on the video page"))?;
    let state: Value = serde_json::from_str(&state)
        .map_err(|e| ExtractError::parse(ID, format!("page state: {e}")))?;
    let detail = state
        .get("__DEFAULT_SCOPE__")
        .and_then(|s| s.get(patches.str(ID, name::detail_key, DETAIL_KEY)))
        .ok_or_else(|| ExtractError::parse(ID, "no video detail in the page state"))?;
    match number(&detail["statusCode"]) {
        Some(0) | None => {}
        Some(status) => return Err(refusal(status)),
    }
    let item = &detail["itemInfo"]["itemStruct"];
    if !item.is_object() {
        return Err(ExtractError::parse(ID, "no item in the video detail"));
    }
    if item.get("imagePost").is_some_and(|v| !v.is_null()) {
        return Err(ExtractError::NotSupported(PHOTO_POSTS));
    }
    let id = text(&item["id"]).ok_or_else(|| ExtractError::parse(ID, "item has no id"))?;

    let formats = formats(item);
    if formats.is_empty() {
        // Posts marked as sensitive come without their files.
        if item["isContentClassified"] == Value::Bool(true) {
            return Err(ExtractError::LoginRequired);
        }
        return Err(ExtractError::NoMedia(page_url.clone()));
    }

    let author = &item["author"];
    let handle = text(&author["uniqueId"]);
    let webpage_url = Url::parse(&format!(
        "https://www.tiktok.com/@{}/video/{id}",
        handle.as_deref().unwrap_or("")
    ))
    .unwrap_or_else(|_| page_url.clone());
    let caption = text(&item["desc"]);
    let title = caption
        .as_deref()
        .and_then(|c| title_from_text(c, TITLE_CHARS))
        .unwrap_or_else(|| format!("TikTok video {id}"));

    let mut info = new_media(ID, id, title, webpage_url, formats);
    info.description = caption;
    info.timestamp = number(&item["createTime"]).and_then(|t| i64::try_from(t).ok());
    info.duration_ms = number(&item["video"]["duration"]).map(|s| s * 1000);
    info.uploader = handle.map(|h| Author {
        name: text(&author["nickname"]).unwrap_or_else(|| h.clone()),
        url: Url::parse(&format!("https://www.tiktok.com/@{h}")).ok(),
        id: Some(h),
    });
    info.thumbnails = ["originCover", "cover", "dynamicCover"]
        .iter()
        .filter_map(|k| link(&item["video"][*k]))
        .map(new_thumbnail)
        .collect();
    info.http_headers.insert(
        "Referer".into(),
        patches.str(ID, name::referer, REFERER).to_owned(),
    );
    if let Some(cookies) = cookies {
        info.http_headers
            .insert("Cookie".into(), cookies.to_owned());
    }
    Ok(info)
}

fn formats(item: &Value) -> Vec<Format> {
    let video = &item["video"];
    let mut out = Vec::new();

    // Watermarked, so first: on a tie the selector prefers later formats.
    if let Some(url) = link(&video["downloadAddr"]) {
        out.push(Format {
            kind: FormatKind::Muxed,
            note: Some("watermarked".into()),
            ..sized(new_format("download", url, "mp4"), video)
        });
    }

    let mut encodings = Vec::new();
    for b in video["bitrateInfo"].as_array().into_iter().flatten() {
        let play = &b["PlayAddr"];
        let Some(url) = play["UrlList"]
            .as_array()
            .and_then(|l| l.iter().find_map(link))
        else {
            continue;
        };
        let id = text(&b["GearName"]).unwrap_or_else(|| format!("q{}", encodings.len()));
        let codec = text(&b["CodecType"]).map(|c| codec_name(&c).to_owned());
        encodings.push(Format {
            kind: FormatKind::Muxed,
            width: small_number(&play["Width"]),
            height: small_number(&play["Height"]),
            fps: number(&b["BitrateFPS"]).map(|n| n as f32),
            tbr_kbps: number(&b["Bitrate"]).and_then(|n| u32::try_from(n / 1000).ok()),
            filesize: number(&play["DataSize"]),
            note: codec
                .as_deref()
                .map(|c| c.to_ascii_uppercase().replace("H26", "H.26")),
            vcodec: codec,
            ..new_format(id, url, "mp4")
        });
    }

    // Usually one of the encodings above; only add it if it isn't.
    if let Some(url) = link(&video["playAddr"])
        && !encodings.iter().any(|f| f.url == url)
    {
        out.push(Format {
            kind: FormatKind::Muxed,
            ..sized(new_format("play", url, "mp4"), video)
        });
    }
    out.extend(encodings);

    if let Some(url) = link(&item["music"]["playUrl"]) {
        out.push(Format {
            kind: FormatKind::AudioOnly,
            note: sound_note(item),
            ..new_format(SOUND, url.clone(), ext_in_link(&url).unwrap_or("m4a"))
        });
    }
    out
}

/// The name of the post's sound, and that it is not the video's own.
///
/// The site keeps the sound as a clip that other videos can use, and a player
/// repeats it when the video goes on for longer. A song is always such a clip.
/// An original sound was mostly made with the video and is as long as it.
fn sound_note(item: &Value) -> Option<String> {
    let music = &item["music"];
    let title = text(&music["title"]);
    let seconds = number(&music["duration"]).filter(|s| *s > 0);
    let is_song = music["original"] != Value::Bool(true);
    let is_as_long = || seconds >= number(&item["video"]["duration"]);
    if !is_song && is_as_long() {
        return title;
    }
    let words = [
        title,
        seconds.map(|seconds| format!("{seconds} s")),
        is_song.then(|| "the song".to_owned()),
        Some("may be shorter than the video".to_owned()),
    ];
    Some(Vec::from_iter(words.into_iter().flatten()).join(", "))
}

/// What kind of file the link of a sound says it is. That of an original sound
/// does (`mime_type=audio_mpeg`), that of a song doesn't.
fn ext_in_link(url: &Url) -> Option<&'static str> {
    let stated = query_value(url, "mime_type")
        .and_then(|mime| ext_from_mime(&mime.replacen('_', "/", 1)))
        .and_then(audio_ext);
    stated.or_else(|| audio_ext(&ext_from_url(url)?))
}

/// The extension for a sound in a file of this kind.
fn audio_ext(ext: &str) -> Option<&'static str> {
    Some(match ext {
        "mp3" => "mp3",
        "m4a" | "mp4" => "m4a",
        "aac" => "aac",
        "ogg" => "ogg",
        _ => return None,
    })
}

/// Asks the server what kind of file the sound is. What its link says of that
/// counts only when the server doesn't tell: the site has sent songs as M4A
/// behind links that call them MP3.
async fn name_the_sound(cx: &ExtractCx, info: &mut MediaInfo) {
    let Some(sound) = info.formats.iter_mut().find(|f| f.id == SOUND) else {
        return;
    };
    let headers: Vec<_> = info.http_headers.clone().into_iter().collect();
    let stated = Looks::default().ext_of(cx, &sound.url, &headers).await;
    if let Some(ext) = stated.and_then(audio_ext) {
        sound.ext = ext.to_owned();
    }
}

/// Width and height from the post's main video, for formats that don't
/// carry their own.
fn sized(format: Format, video: &Value) -> Format {
    Format {
        width: small_number(&video["width"]),
        height: small_number(&video["height"]),
        ..format
    }
}

fn codec_name(codec: &str) -> &str {
    let c = codec.to_ascii_lowercase();
    if c.starts_with("h265") || c.starts_with("bytevc1") || c.starts_with("hev") {
        "h265"
    } else if c.starts_with("h264") || c.starts_with("avc") {
        "h264"
    } else {
        codec
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use allmedia_extract::{Preset, Selection, Selector};
    use serde_json::json;

    const PAGE: &str = include_str!("../tests/fixtures/tiktok-video.html");

    fn url(s: &str) -> Url {
        Url::parse(s).expect("url")
    }

    #[test]
    fn links() {
        for (link, want) in [
            (
                "https://www.tiktok.com/@some.user/video/7012345678901234567",
                Some(Link::Page),
            ),
            (
                "https://www.tiktok.com/@/video/7012345678901234567?_r=1",
                Some(Link::Page),
            ),
            ("https://vm.tiktok.com/ZMabc123/", Some(Link::Page)),
            ("https://vt.tiktok.com/ZSabc123", Some(Link::Page)),
            ("https://www.tiktok.com/t/ZTabc123/", Some(Link::Page)),
            (
                "https://www.tiktok.com/embed/v2/7012345678901234567",
                Some(Link::VideoId("7012345678901234567".into())),
            ),
            (
                "https://m.tiktok.com/v/7012345678901234567.html",
                Some(Link::VideoId("7012345678901234567".into())),
            ),
            (
                "https://www.tiktok.com/@a/photo/7012345678901234567",
                Some(Link::NoVideo(PHOTO_POSTS)),
            ),
            (
                "https://www.tiktok.com/@some.user",
                Some(Link::NoVideo(PROFILES)),
            ),
            (
                "https://tiktok.com/@some_user1/?lang=en",
                Some(Link::NoVideo(PROFILES)),
            ),
            (
                "https://www.tiktok.com/tag/ghana?lang=en",
                Some(Link::NoVideo(TAGS)),
            ),
            (
                "https://www.tiktok.com/music/original-sound-6689804660171082501",
                Some(Link::NoVideo(MUSIC)),
            ),
            (
                "https://www.tiktok.com/search?q=ghana",
                Some(Link::NoVideo(SEARCHES)),
            ),
            (
                "https://www.tiktok.com/search/video?q=ghana",
                Some(Link::NoVideo(SEARCHES)),
            ),
            (
                "https://www.tiktok.com/@some.user/live",
                Some(Link::NoVideo(LIVE_ROOMS)),
            ),
            (
                "https://www.tiktok.com/live",
                Some(Link::NoVideo(LIVE_ROOMS)),
            ),
            (
                "https://m.tiktok.com/share/live/7210809319192726273",
                Some(Link::NoVideo(LIVE_ROOMS)),
            ),
            ("https://www.tiktok.com/@", None),
            ("https://www.tiktok.com/@/live", None),
            ("https://www.tiktok.com/tag/", None),
            ("https://www.tiktok.com/live/creators/en-US/", None),
            ("https://support.tiktok.com/live/x", None),
            ("https://seller.tiktok.com/live", None),
            ("https://newsroom.tiktok.com/search/abc", None),
            ("https://developers.tiktok.com/search?q=a", None),
            ("https://ads.tiktok.com/music/abc", None),
            ("https://ads.tiktok.com/tag/abc", None),
            ("https://www.tiktok.com/explore", None),
            ("https://www.tiktok.com/", None),
            ("https://www.tiktok.com/@a/video/notanid", None),
            ("https://tiktok.com.example/@a/video/1", None),
            ("https://vm.tiktok.com/", None),
        ] {
            assert_eq!(classify(&url(link)), want, "{link}");
        }
    }

    #[tokio::test]
    async fn other_pages_are_named_without_a_request() {
        use allmedia_net::{Net, NetConfig, RetryPolicy};
        // Every request of this client goes to a proxy that isn't there.
        let config = NetConfig {
            proxy: Some(url("http://127.0.0.1:1")),
            retry: RetryPolicy::NONE,
            ..NetConfig::default()
        };
        let cx = ExtractCx::new(Net::new(&config).expect("net"));
        for (path, words) in [
            (
                "@some.user",
                "TikTok profiles aren't supported yet; open a video and copy its link",
            ),
            (
                "tag/ghana",
                "TikTok tag pages aren't supported yet; open a video and copy its link",
            ),
            (
                "music/a-sound-1",
                "TikTok music pages aren't supported yet; open a video and copy its link",
            ),
            (
                "search?q=ghana",
                "TikTok search pages aren't supported yet; open a video and copy its link",
            ),
            ("@some.user/live", "TikTok live rooms aren't supported yet"),
            (
                "@some.user/photo/1",
                "TikTok photo posts aren't supported yet",
            ),
        ] {
            let link = url(&format!("https://www.tiktok.com/{path}"));
            let err = TikTok.extract(&cx, &link).await.expect_err(path);
            assert!(matches!(err, ExtractError::NotSupported(_)), "{err:?}");
            assert_eq!(err.to_string(), words);
        }
    }

    #[test]
    fn where_a_request_ends_up() {
        let landed = |s: &str| not_a_video(&url(s));
        // A dead short link, checked on 2026-12-25.
        assert!(matches!(
            landed("https://www.tiktok.com/?_r=1"),
            Some(ExtractError::NotFound)
        ));
        assert!(matches!(
            landed("https://www.tiktok.com/login?redirect_url=x"),
            Some(ExtractError::LoginRequired)
        ));
        let what = |s: &str| landed(s).map(|e| e.to_string());
        assert_eq!(
            what("https://www.tiktok.com/@some.user?_r=1").as_deref(),
            Some("TikTok profiles aren't supported yet; open a video and copy its link")
        );
        // Where a shared live room lands.
        assert_eq!(
            what("https://www.tiktok.com/@some.user/live?_r=1").as_deref(),
            Some("TikTok live rooms aren't supported yet")
        );
        assert_eq!(
            what("https://www.tiktok.com/@a/photo/7012345678901234567").as_deref(),
            Some("TikTok photo posts aren't supported yet")
        );
        assert_eq!(
            what("https://www.tiktok.com/@/video/7012345678901234567"),
            None
        );
    }

    #[test]
    fn reads_the_video_page() {
        let page = url("https://www.tiktok.com/@/video/7000000000000000001");
        let info = from_page(
            &page,
            PAGE,
            Some("tt_chain_token=abc; ttwid=1"),
            &PatchSet::new(),
        )
        .expect("info");

        assert_eq!(info.id, "7000000000000000001");
        assert_eq!(info.title, "Morning walk by the lagoon 🌅");
        assert_eq!(
            info.webpage_url.as_str(),
            "https://www.tiktok.com/@sample.creator/video/7000000000000000001"
        );
        assert_eq!(info.duration_ms, Some(15_000));
        assert_eq!(info.timestamp, Some(1_700_000_000));
        let uploader = info.uploader.as_ref().expect("uploader");
        assert_eq!(uploader.name, "Sample Creator");
        assert_eq!(uploader.id.as_deref(), Some("sample.creator"));
        assert_eq!(info.thumbnails.len(), 2);
        assert_eq!(info.http_headers["Cookie"], "tt_chain_token=abc; ttwid=1");
        assert_eq!(info.http_headers["Referer"], "https://www.tiktok.com/");

        let ids: Vec<&str> = info.formats.iter().map(|f| f.id.as_str()).collect();
        // playAddr is the same file as the first encoding, so not repeated.
        assert_eq!(
            ids,
            [
                "download",
                "normal_720_0",
                "bytevc1_1080_1",
                "lowest_540_0",
                "sound"
            ]
        );
        let hd = &info.formats[2];
        assert_eq!((hd.width, hd.height), (Some(1080), Some(1920)));
        assert_eq!(hd.vcodec.as_deref(), Some("h265"));
        assert_eq!(hd.filesize, Some(5_123_456));
        assert_eq!(hd.tbr_kbps, Some(2_700));
        let sound = &info.formats[4];
        assert_eq!(sound.kind, FormatKind::AudioOnly);
        assert_eq!(sound.ext, "mp3");

        // Best picks the 1080p encoding. Heights are of the (portrait) frame,
        // so TikTok's "720p" is 1280 high; the watermarked file ties on
        // height and loses on bitrate.
        let pick = |s: &str| match Selector::parse(s)
            .expect("selector")
            .select(&info.formats, info.duration_ms)
        {
            Some(Selection::Single(f)) => f.id.clone(),
            other => panic!("{s}: {other:?}"),
        };
        assert_eq!(pick("b"), "bytevc1_1080_1");
        // The sound of the post never takes the place of the video's own.
        for preset in [Preset::Best, Preset::MaxHeight(720), Preset::Compatible] {
            assert_ne!(pick(&preset.selector()), "sound", "{preset:?}");
        }
        assert_eq!(pick("b[height<=1280]"), "normal_720_0");
        assert_eq!(pick("ba"), "sound");
    }

    #[test]
    fn what_the_link_of_a_sound_says() {
        for (link, want) in [
            (
                "https://cdn.example/a/?a=1&mime_type=audio_mpeg&rc=x",
                Some("mp3"),
            ),
            ("https://cdn.example/a/?mime_type=audio_mp4", Some("m4a")),
            ("https://cdn.example/a/?mime_type=video_mp4", Some("m4a")),
            ("https://cdn.example/obj/sound.mp3", Some("mp3")),
            ("https://cdn.example/obj/sound.M4A?mime_type=", Some("m4a")),
            ("https://cdn.example/obj/946baef7dd7c4357af69f109", None),
            (
                "https://cdn.example/obj/page.html?mime_type=text_html",
                None,
            ),
        ] {
            assert_eq!(ext_in_link(&url(link)), want, "{link}");
        }
    }

    /// The link of a song doesn't say what kind of file it is. Its server does.
    #[tokio::test]
    async fn the_sound_of_a_post() {
        use allmedia_net::{Net, NetConfig};
        use allmedia_testkit::{Page, serve_pages_logged};
        const SONG: &str = include_str!("../tests/fixtures/tiktok-song.html");
        const PATH: &str = "/obj/tos-alisg-ve-2774/946baef7dd7c4357af69f10968c5bdae";

        let cx = ExtractCx::new(Net::new(&NetConfig::default()).expect("net"));
        let page = url("https://www.tiktok.com/@/video/7000000000000000002");
        for (stated, status, want) in [
            ("audio/mp4", 200, "m4a"),
            ("audio/mpeg", 200, "mp3"),
            // Nothing to go by: a song was never seen as anything else.
            ("application/octet-stream", 200, "m4a"),
            ("text/html", 200, "m4a"),
            ("audio/mpeg", 503, "m4a"),
        ] {
            let sound = Page::new(PATH, stated, "sound").with_status(status);
            let server = serve_pages_logged(vec![sound]).await;
            let song = SONG.replace("https://sf16-ies-music-sg.tiktokcdn.example", &server.base);
            let mut info = from_page(&page, &song, Some("tt_chain_token=abc"), &PatchSet::new())
                .expect("info");
            name_the_sound(&cx, &mut info).await;
            let sound = info.formats.last().expect("sound");
            assert_eq!(sound.id, "sound");
            assert_eq!(sound.ext, want, "{stated} {status}");
            assert_eq!(
                sound.note.as_deref(),
                Some("Sample Song, 12 s, the song, may be shorter than the video")
            );
            // One small question, as the file itself has to be asked for.
            let asked = server.requests_to(PATH);
            assert_eq!(asked.len(), 1);
            assert_eq!(asked[0].header("range"), Some("bytes=0-0"));
            assert_eq!(asked[0].header("cookie"), Some("tt_chain_token=abc"));
            assert_eq!(asked[0].header("referer"), Some("https://www.tiktok.com/"));
        }

        // The link of an original sound says it is MP3. The server knows better,
        // unless it doesn't say.
        const ORIGINAL: &str = "/28b5efbb/6b309204/video/tos/useast2a/fdec9588/\
                                ?a=1233&bt=125&mime_type=audio_mpeg&rc=c2FtcGxl";
        for (stated, want) in [
            ("audio/mp4", "m4a"),
            ("audio/mpeg", "mp3"),
            ("application/octet-stream", "mp3"),
        ] {
            let sound = Page::new(ORIGINAL, stated, "sound");
            let server = serve_pages_logged(vec![sound]).await;
            let original = PAGE.replace("https://v77.tiktokcdn.example", &server.base);
            let mut info = from_page(&page, &original, None, &PatchSet::new()).expect("info");
            name_the_sound(&cx, &mut info).await;
            let sound = info.formats.last().expect("sound");
            assert!(sound.url.as_str().starts_with(&server.base));
            assert_eq!(sound.ext, want, "{stated}");
            assert_eq!(server.requests_to(ORIGINAL).len(), 1);
        }
    }

    #[test]
    fn what_the_note_of_a_sound_says() {
        for (music, want) in [
            // As long as the video, and made with it.
            (
                json!({"title": "original sound", "original": true, "duration": 27}),
                Some("original sound"),
            ),
            (
                json!({"title": "original sound", "original": true, "duration": 12}),
                Some("original sound, 12 s, may be shorter than the video"),
            ),
            (
                json!({"title": "Big Fun", "original": false, "duration": 12}),
                Some("Big Fun, 12 s, the song, may be shorter than the video"),
            ),
            // The length that the site gives a song need not be the clip's.
            (
                json!({"title": "Big Fun", "original": false, "duration": 60}),
                Some("Big Fun, 60 s, the song, may be shorter than the video"),
            ),
            (
                json!({"title": "Big Fun"}),
                Some("Big Fun, the song, may be shorter than the video"),
            ),
            (json!({}), Some("the song, may be shorter than the video")),
        ] {
            let item = json!({"music": music, "video": {"duration": 27}});
            assert_eq!(sound_note(&item).as_deref(), want, "{music}");
        }
    }

    #[test]
    fn status_codes() {
        let page = url("https://www.tiktok.com/@/video/1");
        let error = |status: u64| {
            let html = format!(
                r#"<script id="{STATE_SCRIPT_ID}">{{"__DEFAULT_SCOPE__":{{"{DETAIL_KEY}":{{"statusCode":{status}}}}}}}</script>"#
            );
            from_page(&page, &html, None, &PatchSet::new()).expect_err("refused")
        };
        for gone in [10202, 10204, 10217, 10220, 10221, 10241, 10246] {
            assert!(matches!(error(gone), ExtractError::NotFound), "{gone}");
        }
        for login in [10102, 10213, 10214, 10216, 10222, 10240, 203005] {
            assert!(
                matches!(error(login), ExtractError::LoginRequired),
                "{login}"
            );
        }
        for region in [10231, 203007] {
            assert!(
                matches!(error(region), ExtractError::GeoBlocked),
                "{region}"
            );
        }
        assert!(matches!(error(10239), ExtractError::NotSupported(_)));
        for other in [10101, 10215, 99999] {
            assert_eq!(
                error(other).to_string(),
                format!("the site refused: TikTok answered with status {other}")
            );
        }
    }

    #[test]
    fn failures() {
        let page = url("https://www.tiktok.com/@/video/1");
        let none = PatchSet::new();
        let state = |json: &str| {
            format!(
                r#"<script id="__UNIVERSAL_DATA_FOR_REHYDRATION__" type="application/json">{json}</script>"#
            )
        };
        let gone = state(r#"{"__DEFAULT_SCOPE__":{"webapp.video-detail":{"statusCode":10204}}}"#);
        assert!(matches!(
            from_page(&page, &gone, None, &none),
            Err(ExtractError::NotFound)
        ));

        let photo = state(
            r#"{"__DEFAULT_SCOPE__":{"webapp.video-detail":{"statusCode":0,
                "itemInfo":{"itemStruct":{"id":"1","imagePost":{"images":[]}}}}}}"#,
        );
        assert!(matches!(
            from_page(&page, &photo, None, &none),
            Err(ExtractError::NotSupported(_))
        ));

        let classified = state(
            r#"{"__DEFAULT_SCOPE__":{"webapp.video-detail":{"statusCode":0,
                "itemInfo":{"itemStruct":{"id":"1","isContentClassified":true}}}}}"#,
        );
        assert!(matches!(
            from_page(&page, &classified, None, &none),
            Err(ExtractError::LoginRequired)
        ));

        let layout_changed = "<html><body>new layout</body></html>";
        let err = from_page(&page, layout_changed, None, &none).expect_err("parse");
        assert!(err.to_string().contains("may need an update"), "{err}");

        // A renamed script can be fixed with a patch, without a rebuild.
        let renamed = PAGE.replace(STATE_SCRIPT_ID, "__NEW_STATE__");
        assert!(from_page(&page, &renamed, None, &none).is_err());
        let mut patches = PatchSet::new();
        patches.set(ID, "state_script_id", "__NEW_STATE__".into());
        assert!(from_page(&page, &renamed, None, &patches).is_ok());
    }
}
