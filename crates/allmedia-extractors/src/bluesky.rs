//! Bluesky posts (bsky.app). See `docs/extractors/bluesky.md`.

use allmedia_extract::{
    BoxFuture, ExtractCx, ExtractError, Extraction, Extractor, PatchSet, Url,
    types::{Author, FileInfo, Format, MediaInfo, Playlist, PlaylistEntry, Subtitle, Thumbnail},
    util::{ext_from_mime, link, new_format, new_media, text, title_from_text},
};
use serde_json::Value;

const ID: &str = "bluesky";

/// Defaults for values kept in the [`PatchSet`].
const API_BASE: &str = "https://public.api.bsky.app";
const DID_DIRECTORY: &str = "https://plc.directory";
const SIGNED_IN_LABEL: &str = "!no-unauthenticated";
const PICTURE_EXT: &str = "webp";

/// Longest title made from a post's text.
const TITLE_CHARS: usize = 80;
/// An aspect ratio with a side below this is a ratio (`16:9`), not a size.
const MIN_PIXELS: u32 = 100;

/// Bluesky posts (bsky.app): videos, pictures and links to other sites.
#[derive(Debug, Clone, Copy, Default)]
pub struct Bluesky;

/// A post, as a link names it.
#[derive(Debug, PartialEq, Eq)]
struct PostRef {
    /// The author's handle or DID.
    actor: String,
    /// The post's key within the author's posts.
    rkey: String,
}

fn classify(url: &Url) -> Option<PostRef> {
    let host = url.host_str()?;
    if !matches!(url.scheme(), "http" | "https") || !matches!(host, "bsky.app" | "www.bsky.app") {
        return None;
    }
    let parts: Vec<&str> = url.path_segments()?.filter(|s| !s.is_empty()).collect();
    let ["profile", actor, "post", rkey] = parts.as_slice() else {
        return None;
    };
    // Some apps escape the colons of a DID when they share a link.
    let actor = actor.replace("%3A", ":").replace("%3a", ":");
    let is_did = actor.starts_with("did:plc:") || actor.starts_with("did:web:");
    let is_handle = actor.contains('.') && !actor.contains(':');
    let word = |s: &str, extra: &str| {
        !s.is_empty()
            && s.chars()
                .all(|c| c.is_ascii_alphanumeric() || extra.contains(c))
    };
    ((is_did || is_handle) && word(&actor, ".-:") && word(rkey, "._~:-")).then(|| PostRef {
        actor,
        rkey: (*rkey).to_owned(),
    })
}

impl Extractor for Bluesky {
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
            let post = classify(url).ok_or_else(|| ExtractError::Unsupported(url.clone()))?;
            let request = thread_url(&post, cx.patches())?;
            let thread: Value = cx.get_json(ID, &request, &[]).await.map_err(explain)?;
            match from_thread(&thread, url, cx.patches())? {
                Found::Done(extraction) => Ok(extraction),
                Found::Video { mut info, upload } => {
                    // The stream is usable on its own, so an account without
                    // a usable data server only costs the original file.
                    if let Some(server) = data_server(cx, &upload.did).await? {
                        add_upload(&mut info, &upload, &server);
                    }
                    Ok(Extraction::Media(info))
                }
            }
        })
    }
}

fn thread_url(post: &PostRef, patches: &PatchSet) -> Result<Url, ExtractError> {
    let base = patches.str(ID, "api_base", API_BASE).trim_end_matches('/');
    let mut url = Url::parse(&format!("{base}/xrpc/app.bsky.feed.getPostThread"))
        .map_err(|e| ExtractError::parse(ID, format!("api_base: {e}")))?;
    url.query_pairs_mut()
        .append_pair(
            "uri",
            &format!("at://{}/app.bsky.feed.post/{}", post.actor, post.rkey),
        )
        .append_pair("depth", "0")
        .append_pair("parentHeight", "0");
    Ok(url)
}

/// The API answers 400 for a post or author that doesn't exist. The body says
/// so too, but a 400 can't mean anything else for the links we accept.
fn explain(e: ExtractError) -> ExtractError {
    match e.http_status() {
        Some(400 | 404) => ExtractError::NotFound,
        Some(429) => ExtractError::RateLimited,
        _ => e,
    }
}

/// What a post turned out to hold.
#[derive(Debug)]
enum Found {
    Done(Extraction),
    /// A video whose original upload can still be looked up.
    Video {
        info: Box<MediaInfo>,
        upload: Upload,
    },
}

/// The files the author uploaded, as the post's record names them.
#[derive(Debug, Default)]
struct Upload {
    did: String,
    cid: String,
    ext: &'static str,
    size: Option<u64>,
    pixels: Option<(u32, u32)>,
    /// Language and blob id of each caption file.
    captions: Vec<(String, String)>,
}

/// A post seen on its own or quoted in another; the API lays the two out
/// differently.
#[derive(Clone, Copy)]
struct Post<'a> {
    uri: &'a Value,
    author: &'a Value,
    record: &'a Value,
    embed: &'a Value,
}

impl<'a> Post<'a> {
    /// The embed that holds media, as shown and as recorded. A post that
    /// quotes another and has media of its own wraps both.
    fn media(&self) -> (&'a Value, &'a Value) {
        let inner = |v: &'a Value| {
            if v["media"].is_object() {
                &v["media"]
            } else {
                v
            }
        };
        (inner(self.embed), inner(&self.record["embed"]))
    }

    fn quoted(&self) -> Option<Post<'a>> {
        let outer = &self.embed["record"];
        let view = if outer["record"].is_object() {
            &outer["record"]
        } else {
            outer
        };
        // Blocked, deleted and non-post quotes have no `value`.
        view["value"].is_object().then(|| Post {
            uri: &view["uri"],
            author: &view["author"],
            record: &view["value"],
            embed: &view["embeds"][0],
        })
    }

    /// The author asked apps not to show their posts to signed-out people.
    fn signed_in_only(&self, label: &str) -> bool {
        self.author["labels"]
            .as_array()
            .is_some_and(|l| l.iter().any(|l| l["val"] == label))
    }

    fn rkey(&self) -> Option<&'a str> {
        self.uri.as_str()?.rsplit('/').next()
    }

    /// The handle, unless the network marked it as not checking out.
    fn handle(&self) -> Option<String> {
        text(&self.author["handle"]).filter(|h| h != "handle.invalid")
    }

    fn author_name(&self) -> Option<String> {
        text(&self.author["displayName"])
            .or_else(|| self.handle())
            .or_else(|| text(&self.author["did"]))
    }

    fn title(&self) -> String {
        text(&self.record["text"])
            .and_then(|t| title_from_text(&t, TITLE_CHARS))
            .unwrap_or_else(|| match self.author_name() {
                Some(name) => format!("{name} on Bluesky"),
                None => "Bluesky post".into(),
            })
    }

    fn page(&self) -> Option<Url> {
        let actor = self.handle().or_else(|| text(&self.author["did"]))?;
        Url::parse(&format!(
            "https://bsky.app/profile/{actor}/post/{}",
            self.rkey()?
        ))
        .ok()
    }
}

/// Reads the media from a post-thread reply. No I/O.
fn from_thread(thread: &Value, asked: &Url, patches: &PatchSet) -> Result<Found, ExtractError> {
    let node = &thread["thread"];
    if let Some("app.bsky.feed.defs#notFoundPost" | "app.bsky.feed.defs#blockedPost") =
        node["$type"].as_str()
    {
        return Err(ExtractError::NotFound);
    }
    let post = &node["post"];
    if !post["record"].is_object() {
        return Err(ExtractError::parse(ID, "no post in the thread"));
    }
    let post = Post {
        uri: &post["uri"],
        author: &post["author"],
        record: &post["record"],
        embed: &post["embed"],
    };
    let label = patches.str(ID, "signed_in_label", SIGNED_IN_LABEL);
    for post in [Some(post), post.quoted()].into_iter().flatten() {
        if post.signed_in_only(label) {
            return Err(ExtractError::LoginRequired);
        }
        if let Some(found) = from_post(&post, asked, patches)? {
            return Ok(found);
        }
    }
    Err(ExtractError::NoMedia(asked.clone()))
}

fn from_post(
    post: &Post<'_>,
    asked: &Url,
    patches: &PatchSet,
) -> Result<Option<Found>, ExtractError> {
    let (view, record) = post.media();
    let page = post.page().unwrap_or_else(|| asked.clone());

    if let Some(stream) = link(&view["playlist"]) {
        return video(post, view, record, stream, page).map(Some);
    }

    let pictures: Vec<Url> = view["images"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|i| link(&i["fullsize"]))
        .collect();
    if let [picture] = pictures.as_slice() {
        let ext = picture_ext(picture, patches);
        let name = format!("{}.{ext}", post.title());
        let file = FileInfo::new(ID, name, picture.clone(), page);
        return Ok(Some(Found::Done(Extraction::File(Box::new(file)))));
    }
    if !pictures.is_empty() {
        return Ok(Some(Found::Done(Extraction::Playlist(Playlist {
            extractor: ID.into(),
            id: post_id(post)?,
            title: Some(post.title()),
            webpage_url: page,
            entries: pictures
                .into_iter()
                .map(|url| PlaylistEntry::Url { url })
                .collect(),
        }))));
    }

    Ok(link(&view["external"]["uri"]).map(|to| Found::Done(Extraction::Redirect(to))))
}

fn video(
    post: &Post<'_>,
    view: &Value,
    record: &Value,
    stream: Url,
    page: Url,
) -> Result<Found, ExtractError> {
    // The ladder behind the playlist tops out at its own sizes, so the
    // post's aspect ratio says nothing about this format.
    let formats = vec![Format {
        ext: "mp4".into(),
        ..new_format("hls", stream, "m3u8")
    }];
    let mut info = new_media(ID, post_id(post)?, post.title(), page, formats);
    info.description = text(&post.record["text"]);
    info.timestamp = post.record["createdAt"].as_str().and_then(unix_time);
    info.uploader = post.author_name().map(|name| Author {
        name,
        id: post.handle(),
        url: text(&post.author["did"])
            .and_then(|did| Url::parse(&format!("https://bsky.app/profile/{did}")).ok()),
    });
    info.thumbnails = link(&view["thumbnail"])
        .map(|url| Thumbnail {
            url,
            width: None,
            height: None,
        })
        .into_iter()
        .collect();
    let info = Box::new(info);

    let blob = &record["video"];
    let (Some(did), Some(cid)) = (
        text(&post.author["did"]),
        text(&blob["ref"]["$link"]).or_else(|| text(&view["cid"])),
    ) else {
        return Ok(Found::Done(Extraction::Media(info)));
    };
    let side = |name: &str| {
        view["aspectRatio"][name]
            .as_u64()
            .and_then(|n| u32::try_from(n).ok())
            .filter(|n| *n >= MIN_PIXELS)
    };
    let upload = Upload {
        did,
        cid,
        ext: blob["mimeType"]
            .as_str()
            .and_then(ext_from_mime)
            .unwrap_or("mp4"),
        size: blob["size"].as_u64(),
        pixels: side("width").zip(side("height")),
        captions: record["captions"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|c| Some((text(&c["lang"])?, text(&c["file"]["ref"]["$link"])?)))
            .collect(),
    };
    Ok(Found::Video { info, upload })
}

fn post_id(post: &Post<'_>) -> Result<String, ExtractError> {
    post.rkey()
        .filter(|k| !k.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| ExtractError::parse(ID, "post has no uri"))
}

/// Picture links name no type, or name it after an `@`.
fn picture_ext(url: &Url, patches: &PatchSet) -> String {
    match url.path().rsplit_once('@') {
        Some((_, "jpeg")) => "jpg".into(),
        Some((_, ext @ ("jpg" | "png" | "webp"))) => ext.into(),
        _ => patches.str(ID, "picture_ext", PICTURE_EXT).into(),
    }
}

/// Adds the file as the author uploaded it, and its captions.
fn add_upload(info: &mut MediaInfo, upload: &Upload, server: &Url) {
    let blob = |cid: &str| {
        let mut url = server.join("/xrpc/com.atproto.sync.getBlob").ok()?;
        url.query_pairs_mut()
            .append_pair("did", &upload.did)
            .append_pair("cid", cid);
        Some(url)
    };
    // Last: it is what the stream was made from, so never worse.
    if let Some(url) = blob(&upload.cid) {
        info.formats.push(Format {
            width: upload.pixels.map(|p| p.0),
            height: upload.pixels.map(|p| p.1),
            filesize: upload.size,
            note: Some("Original".into()),
            ..new_format("source", url, upload.ext)
        });
    }
    for (lang, cid) in &upload.captions {
        if let Some(url) = blob(cid) {
            info.subtitles.push(Subtitle {
                lang: lang.clone(),
                url,
                ext: "vtt".into(),
                auto_generated: false,
            });
        }
    }
}

/// The server that keeps an account's files, from the account's DID document.
/// `None` if the account has no document or none that names a usable server.
async fn data_server(cx: &ExtractCx, did: &str) -> Result<Option<Url>, ExtractError> {
    let Some(url) = did_document_url(did, cx.patches()) else {
        return Ok(None);
    };
    match cx.get_json::<Value>(ID, &url, &[]).await {
        Ok(document) => Ok(server_in(&document)),
        Err(e) => lookup_failed(e, did).map_or(Ok(None), Err),
    }
}

/// The error to report when a DID document can't be had, or `None` if there
/// just isn't one. A failed lookup is worth another try; keeping quiet about
/// it would make the original file look as if it didn't exist.
fn lookup_failed(e: ExtractError, did: &str) -> Option<ExtractError> {
    match e.http_status() {
        Some(429) => Some(ExtractError::RateLimited),
        Some(status) if status < 500 => None,
        // An author's own site may be gone for good. The directory isn't.
        _ => (did.starts_with("did:plc:") && matches!(e, ExtractError::Net(_))).then_some(e),
    }
}

fn did_document_url(did: &str, patches: &PatchSet) -> Option<Url> {
    if let Some(host) = did.strip_prefix("did:web:") {
        // The host is whatever the account claims: take public names only.
        let url = Url::parse(&format!("https://{host}/.well-known/did.json")).ok()?;
        return is_public_name(&url).then_some(url);
    }
    let key = did.strip_prefix("did:plc:")?;
    if key.is_empty() || !key.bytes().all(|b| b.is_ascii_alphanumeric()) {
        return None;
    }
    let base = patches.str(ID, "did_directory", DID_DIRECTORY);
    Url::parse(&format!("{}/{did}", base.trim_end_matches('/'))).ok()
}

fn server_in(document: &Value) -> Option<Url> {
    document["service"]
        .as_array()?
        .iter()
        .filter(|s| s["type"] == "AtprotoPersonalDataServer")
        .find_map(|s| link(&s["serviceEndpoint"]))
        .filter(|url| url.scheme() == "https" && is_public_name(url))
}

/// A plain host with a dot in it: no address, port or local name.
fn is_public_name(url: &Url) -> bool {
    url.port().is_none()
        && url.domain().is_some_and(|d| {
            // `localhost.` is the same name as `localhost`.
            let d = d.trim_end_matches('.');
            d.contains('.') && !d.ends_with(".local") && !d.ends_with(".localhost")
        })
}

fn two_digits(n: &i64) -> bool {
    (0..100).contains(n)
}

/// Unix seconds from an RFC 3339 time such as `2024-10-21T15:06:12.244Z`.
fn unix_time(s: &str) -> Option<i64> {
    let (date, time) = s.trim().split_once(['T', 't', ' '])?;
    let mut date = date.splitn(3, '-').map(|n| n.parse::<i64>().ok());
    let (year, month, day) = (date.next()??, date.next()??, date.next()??);
    let zone_at = time.find(['Z', 'z', '+', '-'])?;
    let (clock, zone) = time.split_at(zone_at);
    let mut clock = clock.split('.').next()?.splitn(3, ':');
    let mut part = || clock.next()?.parse::<i64>().ok().filter(two_digits);
    let (hour, minute, second) = (part()?, part()?, part()?);
    let offset = match zone.split_at_checked(1)? {
        ("Z" | "z", "") => 0,
        (sign, rest) => {
            let (h, m) = rest.split_once(':')?;
            let h = h.parse::<i64>().ok().filter(two_digits)?;
            let m = m.parse::<i64>().ok().filter(two_digits)?;
            let seconds = h * 3600 + m * 60;
            if sign == "-" { -seconds } else { seconds }
        }
    };
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) || !(0..=9999).contains(&year) {
        return None;
    }
    // Days since 1970-01-01, counting years from March so that a leap day
    // comes last.
    let (y, m) = if month > 2 {
        (year, month - 3)
    } else {
        (year - 1, month + 9)
    };
    let days =
        365 * y + y.div_euclid(4) - y.div_euclid(100) + y.div_euclid(400) + (153 * m + 2) / 5 + day
            - 1
            - 719_468;
    Some(days * 86_400 + hour * 3600 + minute * 60 + second - offset)
}

#[cfg(test)]
mod tests {
    use super::*;
    use allmedia_extract::types::{FormatKind, Protocol};

    fn url(s: &str) -> Url {
        Url::parse(s).expect("url")
    }

    #[test]
    fn links() {
        for (link, want) in [
            (
                "https://bsky.app/profile/sample.example/post/3kabcdefghi2x",
                Some(("sample.example", "3kabcdefghi2x")),
            ),
            (
                "https://www.bsky.app/profile/sample.example/post/3kabcdefghi2x/?ref=x",
                Some(("sample.example", "3kabcdefghi2x")),
            ),
            (
                "https://bsky.app/profile/did:plc:aaaabbbbccccddddeeeeffff/post/3k",
                Some(("did:plc:aaaabbbbccccddddeeeeffff", "3k")),
            ),
            (
                "https://bsky.app/profile/did%3Aweb%3Asample.example/post/3k",
                Some(("did:web:sample.example", "3k")),
            ),
            ("https://bsky.app/profile/sample.example", None),
            ("https://bsky.app/profile/sample.example/feed/news", None),
            ("https://bsky.app/profile/sample.example/lists/3k", None),
            ("https://bsky.app/profile/sample.example/post/", None),
            (
                "https://bsky.app/profile/sample.example/post/3k/liked-by",
                None,
            ),
            ("https://bsky.app/profile/nodots/post/3k", None),
            ("https://bsky.app/profile/a.example/post/3k%2F..", None),
            ("https://bsky.app.example/profile/a.example/post/3k", None),
            ("https://notbsky.app/profile/a.example/post/3k", None),
            ("ftp://bsky.app/profile/a.example/post/3k", None),
        ] {
            let want = want.map(|(actor, rkey)| PostRef {
                actor: actor.into(),
                rkey: rkey.into(),
            });
            assert_eq!(classify(&url(link)), want, "{link}");
        }
    }

    const VIDEO: &str = include_str!("../tests/fixtures/bluesky-video.json");
    const PICTURES: &str = include_str!("../tests/fixtures/bluesky-pictures.json");
    const QUOTE: &str = include_str!("../tests/fixtures/bluesky-quote.json");
    const LINK: &str = include_str!("../tests/fixtures/bluesky-link.json");
    const SIGNED_IN: &str = include_str!("../tests/fixtures/bluesky-signed-in-only.json");
    const DID: &str = include_str!("../tests/fixtures/bluesky-did.json");

    fn json(s: &str) -> Value {
        serde_json::from_str(s).expect("json")
    }

    fn parse(thread: &Value) -> Result<Found, ExtractError> {
        let asked = url("https://bsky.app/profile/sample.example/post/3k");
        from_thread(thread, &asked, &PatchSet::new())
    }

    #[test]
    fn reads_a_video_post() {
        let Ok(Found::Video { mut info, upload }) = parse(&json(VIDEO)) else {
            panic!("expected a video");
        };
        assert_eq!(info.id, "3kvideo000001");
        assert_eq!(info.title, "Morning walk by the lagoon 🌅");
        assert_eq!(
            info.webpage_url.as_str(),
            "https://bsky.app/profile/sample.example/post/3kvideo000001"
        );
        assert_eq!(info.timestamp, Some(1_729_523_172));
        let uploader = info.uploader.as_ref().expect("uploader");
        assert_eq!(uploader.name, "Sample Author");
        assert_eq!(uploader.id.as_deref(), Some("sample.example"));
        assert_eq!(
            uploader.url.as_ref().map(Url::as_str),
            Some("https://bsky.app/profile/did:plc:sampleauthor000000000001")
        );
        assert_eq!(info.thumbnails.len(), 1);

        let server = server_in(&json(DID)).expect("server");
        add_upload(&mut info, &upload, &server);
        let [hls, source] = info.formats.as_slice() else {
            panic!("{:?}", info.formats);
        };
        assert_eq!((hls.id.as_str(), hls.protocol), ("hls", Protocol::Hls));
        assert_eq!(hls.kind, FormatKind::Muxed);
        assert_eq!(
            (source.id.as_str(), source.protocol),
            ("source", Protocol::Http)
        );
        assert_eq!(source.kind, FormatKind::Muxed);
        assert_eq!(source.ext, "mp4");
        assert_eq!(source.filesize, Some(2_446_223));
        assert_eq!((source.width, source.height), (Some(720), Some(1280)));
        assert_eq!(
            source.url.as_str(),
            "https://data.example/xrpc/com.atproto.sync.getBlob\
             ?did=did%3Aplc%3Asampleauthor000000000001&cid=bafkreisamplevideo"
        );
        assert_eq!(info.subtitles.len(), 1);
        assert_eq!(info.subtitles[0].lang, "en");
    }

    #[test]
    fn a_quoted_video_counts_when_the_post_has_none() {
        let Ok(Found::Video { info, upload }) = parse(&json(QUOTE)) else {
            panic!("expected a video");
        };
        assert_eq!(info.id, "3kvideo000001");
        assert_eq!(info.title, "The quoted video");
        assert_eq!(upload.did, "did:plc:sampleauthor000000000001");
        assert_eq!(
            (upload.cid.as_str(), upload.ext),
            ("bafkreiquotedvideo", "mov")
        );
        // 16:9 is a ratio, not a size.
        assert_eq!(upload.pixels, None);
    }

    #[test]
    fn the_posts_own_media_beats_the_quoted_one() {
        let mut thread = json(QUOTE);
        let post = &mut thread["thread"]["post"];
        let quoted = post["embed"].take();
        post["embed"] = serde_json::json!({
            "$type": "app.bsky.embed.recordWithMedia#view",
            "media": json(PICTURES)["thread"]["post"]["embed"],
            "record": quoted,
        });
        let Ok(Found::Done(Extraction::Playlist(list))) = parse(&thread) else {
            panic!("expected the pictures");
        };
        assert_eq!(list.id, "3kquoting0001");
        assert_eq!(list.title.as_deref(), Some("Look at this"));

        thread["thread"]["post"]["embed"]["media"] = Value::Null;
        assert!(matches!(parse(&thread), Ok(Found::Video { .. })));
    }

    #[test]
    fn pictures() {
        let mut thread = json(PICTURES);
        let Ok(Found::Done(Extraction::Playlist(list))) = parse(&thread) else {
            panic!("expected a playlist");
        };
        assert_eq!(list.title.as_deref(), Some("Sample Author on Bluesky"));
        assert_eq!(list.entries.len(), 2);
        assert!(matches!(
            &list.entries[1],
            PlaylistEntry::Url { url } if url.path().ends_with("/bafkreipictwo")
        ));

        // A single one is a file.
        if let Some(images) = thread["thread"]["post"]["embed"]["images"].as_array_mut() {
            images.truncate(1);
        }
        let Ok(Found::Done(Extraction::File(file))) = parse(&thread) else {
            panic!("expected a file");
        };
        assert_eq!(file.name, "Sample Author on Bluesky.webp");
        assert!(file.url.path().contains("/feed_fullsize/"));

        let none = PatchSet::new();
        for (path, ext) in [("a@jpeg", "jpg"), ("a@png", "png"), ("a", "webp")] {
            let link = url(&format!("https://cdn.example/{path}"));
            assert_eq!(picture_ext(&link, &none), ext);
        }
    }

    #[test]
    fn a_link_to_another_site_is_handed_over() {
        assert!(matches!(
            parse(&json(LINK)),
            Ok(Found::Done(Extraction::Redirect(to))) if to.as_str() == "https://video.example/watch/42"
        ));
    }

    #[test]
    fn failures() {
        assert!(matches!(
            parse(&json(SIGNED_IN)),
            Err(ExtractError::LoginRequired)
        ));
        // The same wish of a quoted author counts too.
        let mut quote = json(QUOTE);
        quote["thread"]["post"]["embed"]["record"]["author"]["labels"] =
            json(SIGNED_IN)["thread"]["post"]["author"]["labels"].clone();
        assert!(matches!(parse(&quote), Err(ExtractError::LoginRequired)));

        for kind in ["notFoundPost", "blockedPost"] {
            let thread = serde_json::json!({
                "thread": { "$type": format!("app.bsky.feed.defs#{kind}") }
            });
            assert!(matches!(parse(&thread), Err(ExtractError::NotFound)));
        }

        let mut words_only = json(LINK);
        words_only["thread"]["post"]["embed"] = Value::Null;
        assert!(matches!(parse(&words_only), Err(ExtractError::NoMedia(_))));

        let err = parse(&json("{}")).expect_err("unknown shape");
        assert!(err.to_string().contains("may need an update"), "{err}");
    }

    #[test]
    fn only_public_servers_are_asked() {
        let none = PatchSet::new();
        let document = |did: &str| did_document_url(did, &none).map(String::from);
        assert_eq!(
            document("did:plc:abc123").as_deref(),
            Some("https://plc.directory/did:plc:abc123")
        );
        assert_eq!(
            document("did:web:sample.example").as_deref(),
            Some("https://sample.example/.well-known/did.json")
        );
        for did in [
            "did:web:localhost",
            "did:web:localhost.",
            "did:web:printer.local.",
            "did:web:127.0.0.1",
            "did:web:sample.example:8080",
            "did:plc:../x",
            "did:key:abc",
        ] {
            assert_eq!(document(did), None, "{did}");
        }
        for server in [
            "http://data.example",
            "https://10.0.0.1",
            "https://localhost",
            "https://localhost.",
            "https://printer.local",
            "https://printer.local.",
            "https://app.localhost.",
        ] {
            let doc = serde_json::json!({ "service": [
                { "type": "AtprotoPersonalDataServer", "serviceEndpoint": server }
            ]});
            assert_eq!(server_in(&doc), None, "{server}");
        }
    }

    #[test]
    fn a_failed_lookup_is_not_a_missing_document() {
        use allmedia_net::{NetError, StatusCode};

        const PLC: &str = "did:plc:abc123";
        const WEB: &str = "did:web:sample.example";
        let page = url("https://plc.directory/did:plc:abc123");
        let answer = |status: StatusCode, did: &str| {
            let url = page.clone();
            lookup_failed(ExtractError::Net(NetError::Status { status, url }), did)
        };
        for did in [PLC, WEB] {
            assert!(matches!(
                answer(StatusCode::TOO_MANY_REQUESTS, did),
                Some(ExtractError::RateLimited)
            ));
            assert!(answer(StatusCode::NOT_FOUND, did).is_none());
            assert!(answer(StatusCode::GONE, did).is_none());
            assert!(lookup_failed(ExtractError::parse(ID, "not JSON"), did).is_none());
        }
        let down = StatusCode::SERVICE_UNAVAILABLE;
        assert!(matches!(answer(down, PLC), Some(ExtractError::Net(_))));
        assert!(answer(down, WEB).is_none());
        let silent = || ExtractError::Net(NetError::NoHost(page.clone()));
        assert!(matches!(
            lookup_failed(silent(), PLC),
            Some(ExtractError::Net(_))
        ));
        assert!(lookup_failed(silent(), WEB).is_none());
    }

    #[test]
    fn times() {
        for (s, want) in [
            ("1970-01-01T00:00:00Z", Some(0)),
            ("2024-02-29T12:00:00.5Z", Some(1_709_208_000)),
            ("2024-02-29T14:00:00+02:00", Some(1_709_208_000)),
            ("2024-02-29T06:30:00-05:30", Some(1_709_208_000)),
            ("2024-13-01T00:00:00Z", None),
            ("2024-02-29T9000000000000000000:00:00Z", None),
            ("2024-02-29T00:00:00+9000000000000000000:00", None),
            ("2024-02-29", None),
            ("soon", None),
        ] {
            assert_eq!(unix_time(s), want, "{s}");
        }
    }
}
