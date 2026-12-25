//! Posts on X (x.com, twitter.com). See `docs/extractors/x.md`.

use allmedia_extract::{
    BoxFuture, ExtractCx, ExtractError, Extraction, Extractor, Url, host_matches,
    types::{Author, Format, FormatKind},
    util::{ext_from_mime, ext_from_url, new_format, title_from_text},
};
use serde_json::Value;

const ID: &str = "x";

/// Where posts and profiles live.
const SITE: &str = "https://x.com";

/// Longest title made from a post's text.
const TITLE_CHARS: usize = 80;

/// What `NotSupported` says for the live kinds.
const LIVE_KINDS: &str = "X broadcasts and Spaces";

/// Posts on X (x.com, twitter.com).
#[derive(Debug, Clone, Copy, Default)]
pub struct X;

/// What an X link points at.
#[derive(Debug, PartialEq, Eq)]
enum Link {
    /// One post. `item` is the number after `/video/` or `/photo/`: the
    /// post's n-th attachment, counted from 1 over pictures and videos alike
    /// (the site numbers a GIF as `/photo/1` and a video that follows a
    /// picture as `/video/2`).
    Post { id: String, item: Option<usize> },
    /// A broadcast or a Space: recognised, not downloadable yet.
    Live,
}

fn classify(url: &Url) -> Option<Link> {
    if !(host_matches(url, "x.com") || host_matches(url, "twitter.com")) {
        return None;
    }
    // Only the site itself: api.x.com, help.x.com and the like are not posts.
    let host = url.host_str()?.trim_end_matches('.').to_ascii_lowercase();
    let sub = host
        .strip_suffix("twitter.com")
        .or_else(|| host.strip_suffix("x.com"))?;
    if !matches!(sub, "" | "www." | "mobile." | "m.") {
        return None;
    }
    let parts: Vec<&str> = url.path_segments()?.filter(|s| !s.is_empty()).collect();
    match parts.as_slice() {
        ["i", "broadcasts" | "spaces", id] if is_word(id) => Some(Link::Live),
        ["i", "status", id, rest @ ..] | ["i", "web", "status", id, rest @ ..] => post(id, rest),
        [user, "status" | "statuses", id, rest @ ..] if is_word(user) => post(id, rest),
        _ => None,
    }
}

/// A post id, and what may follow it: nothing, `/video/<n>` or `/photo/<n>`.
fn post(id: &str, rest: &[&str]) -> Option<Link> {
    let digits = |s: &str| !s.is_empty() && s.len() <= 20 && s.bytes().all(|b| b.is_ascii_digit());
    if !digits(id) {
        return None;
    }
    let item = match rest {
        [] => None,
        ["video" | "photo", n] if digits(n) => Some(n.parse().ok().filter(|n| *n > 0)?),
        _ => return None,
    };
    Some(Link::Post {
        id: id.to_owned(),
        item,
    })
}

/// A handle or an id as the site writes them: letters, digits, underscores.
fn is_word(s: &str) -> bool {
    !s.is_empty() && s.len() <= 32 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

impl Extractor for X {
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
        Box::pin(async move {
            match classify(url) {
                Some(Link::Live) => Err(ExtractError::NotSupported(LIVE_KINDS)),
                _ => Err(ExtractError::Unsupported(url.clone())),
            }
        })
    }
}

/// What a post says about itself, shared by everything attached to it.
#[derive(Debug)]
struct Post {
    id: String,
    /// The post's own page.
    page: Url,
    title: String,
    description: Option<String>,
    timestamp: Option<i64>,
    uploader: Option<Author>,
    /// Pictures, videos and GIFs, in the site's order.
    attachments: Vec<Value>,
}

fn read_post(post: &Value) -> Result<Post, ExtractError> {
    let legacy = &post["legacy"];
    let id = text(&post["rest_id"])
        .or_else(|| text(&legacy["id_str"]))
        .ok_or_else(|| ExtractError::parse(ID, "a post without an id"))?;
    let user = &post["core"]["user_results"]["result"];
    let of_user = |field: &str| text(&user["legacy"][field]).or_else(|| text(&user["core"][field]));
    let (name, handle) = (of_user("name"), of_user("screen_name"));
    let page = match handle {
        Some(handle) => format!("{SITE}/{handle}/status/{id}"),
        None => format!("{SITE}/i/status/{id}"),
    };
    let page =
        Url::parse(&page).map_err(|_| ExtractError::parse(ID, "a post id that makes no link"))?;
    let description = post_text(post);
    let title = description
        .as_deref()
        .and_then(|words| title_from_text(words, TITLE_CHARS))
        .or_else(|| name.map(|name| format!("{name} on X")))
        .unwrap_or_else(|| format!("X post {id}"));
    Ok(Post {
        id: id.to_owned(),
        page,
        title,
        description,
        timestamp: text(&legacy["created_at"]).and_then(timestamp),
        uploader: handle.map(|handle| Author {
            name: name.unwrap_or(handle).to_owned(),
            id: Some(handle.to_owned()),
            url: Url::parse(&format!("{SITE}/{handle}")).ok(),
        }),
        attachments: attachments(post),
    })
}

/// The post's own pictures, videos and GIFs.
fn attachments(post: &Value) -> Vec<Value> {
    let legacy = &post["legacy"];
    [
        &legacy["extended_entities"]["media"],
        &legacy["entities"]["media"],
    ]
    .into_iter()
    .find_map(|list| list.as_array().filter(|list| !list.is_empty()))
    .cloned()
    .unwrap_or_default()
}

/// The formats of one video or GIF attachment, worst to best: the streams
/// first (their quality is not known until the playlist is read), then the
/// MP4 files by bitrate.
fn formats(item: &Value) -> Vec<Format> {
    // A GIF is delivered as an MP4 without sound.
    let kind = if item["type"].as_str() == Some("animated_gif") {
        FormatKind::VideoOnly
    } else {
        FormatKind::Muxed
    };
    let mut streams: Vec<Format> = Vec::new();
    let mut files: Vec<Format> = Vec::new();
    for variant in item["video_info"]["variants"]
        .as_array()
        .into_iter()
        .flatten()
    {
        let Some(url) = link(&variant["url"]) else {
            continue;
        };
        let ext = text(&variant["content_type"])
            .and_then(ext_from_mime)
            .map(str::to_owned)
            .or_else(|| ext_from_url(&url))
            .unwrap_or_else(|| "mp4".to_owned());
        if matches!(ext.as_str(), "m3u8" | "mpd") {
            let id = if ext == "m3u8" { "hls" } else { "dash" };
            if !streams.iter().any(|f| f.id == id) {
                streams.push(Format {
                    kind,
                    ..new_format(id, url, &ext)
                });
            }
            continue;
        }
        // The id comes from the bitrate, which the site keeps to a fixed
        // ladder, so it is the same every time the post is read.
        let kbps = number(&variant["bitrate"])
            .and_then(|b| u32::try_from(b / 1000).ok())
            .filter(|k| *k > 0);
        let frame = frame_in_link(&url);
        let mut id = match kbps {
            Some(k) => format!("http-{k}"),
            None => "http".to_owned(),
        };
        if files.iter().any(|f| f.id == id) {
            // Two encodings at one bitrate: tell them apart by frame size.
            let Some((w, h)) = frame else {
                continue;
            };
            id = format!("{id}-{w}x{h}");
            if files.iter().any(|f| f.id == id) {
                continue;
            }
        }
        files.push(Format {
            kind,
            width: frame.map(|(w, _)| w),
            height: frame.map(|(_, h)| h),
            tbr_kbps: kbps,
            vcodec: codec_in_link(&url).map(str::to_owned),
            ..new_format(id, url, &ext)
        });
    }
    // A lone file with no frame size in its link (a GIF) is the size the
    // attachment says it is.
    if let [only] = files.as_mut_slice()
        && only.width.is_none()
    {
        let original = &item["original_info"];
        only.width = number(&original["width"]).and_then(|n| u32::try_from(n).ok());
        only.height = number(&original["height"]).and_then(|n| u32::try_from(n).ok());
    }
    files.sort_by_key(|f| f.tbr_kbps.unwrap_or(0));
    streams.extend(files);
    streams
}

/// Width and height as the file links carry them: `.../vid/avc1/728x720/...`.
fn frame_in_link(url: &Url) -> Option<(u32, u32)> {
    url.path_segments()?.find_map(|segment| {
        let (w, h) = segment.split_once('x')?;
        let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
        (digits(w) && digits(h)).then(|| Some((w.parse().ok()?, h.parse().ok()?)))?
    })
}

/// The video codec, when the file link names it.
fn codec_in_link(url: &Url) -> Option<&'static str> {
    url.path_segments()?.find_map(|segment| match segment {
        "avc1" => Some("h264"),
        "hevc" | "hvc1" | "hev1" => Some("h265"),
        _ => None,
    })
}

/// The post's words as a reader sees them: links written out in full, the
/// short link that only stands for the attachments dropped, `&amp;` and
/// friends decoded. Long posts keep their whole text in a note.
fn post_text(post: &Value) -> Option<String> {
    let legacy = &post["legacy"];
    let note = &post["note_tweet"]["note_tweet_results"]["result"];
    let (raw, links) = match text(&note["text"]) {
        Some(long) => (long, &note["entity_set"]["urls"]),
        None => (text(&legacy["full_text"])?, &legacy["entities"]["urls"]),
    };
    let written_out = |short: &str| {
        links
            .as_array()
            .into_iter()
            .flatten()
            .find(|l| l["url"].as_str() == Some(short))
            .and_then(|l| text(&l["expanded_url"]))
            .map(str::to_owned)
    };
    let lines: Vec<String> = raw
        .lines()
        .map(|line| {
            let words: Vec<String> = line
                .split_whitespace()
                .filter_map(|word| {
                    if word.starts_with("https://t.co/") || word.starts_with("http://t.co/") {
                        written_out(word)
                    } else {
                        Some(unescape(word))
                    }
                })
                .collect();
            words.join(" ")
        })
        .collect();
    let out = lines.join("\n");
    let out = out.trim();
    (!out.is_empty()).then(|| out.to_owned())
}

/// The site escapes `&`, `<` and `>` in post text and nothing else.
fn unescape(s: &str) -> String {
    if !s.contains('&') {
        return s.to_owned();
    }
    s.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&amp;", "&")
}

/// `Wed May 15 06:53:20 +0000 2024`, the site's way of writing when a post
/// was made, as Unix seconds. It is always in UTC.
fn timestamp(created_at: &str) -> Option<i64> {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let parts: Vec<&str> = created_at.split_whitespace().collect();
    let [_weekday, month, day, clock, "+0000", year] = parts.as_slice() else {
        return None;
    };
    let month = i64::try_from(MONTHS.iter().position(|m| m == month)?).ok()? + 1;
    let day: i64 = day.parse().ok().filter(|d| (1..=31).contains(d))?;
    let year: i64 = year.parse().ok().filter(|y| (1970..=9999).contains(y))?;
    let clock: Vec<i64> = clock.split(':').filter_map(|n| n.parse().ok()).collect();
    let [hour @ 0..=23, minute @ 0..=59, second @ 0..=60] = clock.as_slice() else {
        return None;
    };
    // Days since 1970-01-01, counting years from March so that the leap day
    // comes last.
    let (y, m) = if month > 2 {
        (year, month - 3)
    } else {
        (year - 1, month + 9)
    };
    let (era, year_of_era) = (y.div_euclid(400), y.rem_euclid(400));
    let day_of_year = (153 * m + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    let days = era * 146_097 + day_of_era - 719_468;
    Some(days * 86_400 + hour * 3_600 + minute * 60 + second)
}

/// A string with something in it.
fn text(v: &Value) -> Option<&str> {
    v.as_str().map(str::trim).filter(|s| !s.is_empty())
}

/// A whole number, or a string holding one (the site writes both).
fn number(v: &Value) -> Option<u64> {
    match v {
        Value::Number(n) => n.as_u64(),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

fn link(v: &Value) -> Option<Url> {
    let url = Url::parse(v.as_str()?).ok()?;
    matches!(url.scheme(), "http" | "https").then_some(url)
}

#[cfg(test)]
mod tests {
    use super::*;
    use allmedia_extract::types::Protocol;
    use serde_json::json;

    const VIDEO: &str = include_str!("../tests/fixtures/x-video.json");

    fn url(s: &str) -> Url {
        Url::parse(s).expect("url")
    }

    fn post_link(id: &str, item: Option<usize>) -> Option<Link> {
        Some(Link::Post {
            id: id.to_owned(),
            item,
        })
    }

    #[test]
    fn links() {
        let id = "1700000000000000001";
        for (link, want) in [
            (
                "https://x.com/sample_user/status/1700000000000000001",
                post_link(id, None),
            ),
            (
                "https://twitter.com/sample_user/status/1700000000000000001?s=20&t=abc",
                post_link(id, None),
            ),
            (
                "https://www.x.com/sample_user/status/1700000000000000001/",
                post_link(id, None),
            ),
            (
                "http://mobile.twitter.com/sample_user/status/1700000000000000001",
                post_link(id, None),
            ),
            (
                "https://mobile.x.com/sample_user/status/1700000000000000001",
                post_link(id, None),
            ),
            (
                "https://x.com/sample_user/status/1700000000000000001/video/2",
                post_link(id, Some(2)),
            ),
            (
                "https://x.com/sample_user/status/1700000000000000001/photo/1",
                post_link(id, Some(1)),
            ),
            (
                "https://x.com/i/status/1700000000000000001",
                post_link(id, None),
            ),
            (
                "https://twitter.com/i/web/status/1700000000000000001",
                post_link(id, None),
            ),
            (
                "https://twitter.com/sample_user/statuses/1700000000000000001",
                post_link(id, None),
            ),
            ("https://x.com/i/broadcasts/1AbCdEfGhIjKl", Some(Link::Live)),
            (
                "https://twitter.com/i/spaces/1AbCdEfGhIjKl",
                Some(Link::Live),
            ),
            // Profiles, lists of posts and pages about a post are not posts.
            ("https://x.com/sample_user", None),
            ("https://x.com/sample_user/media", None),
            (
                "https://x.com/sample_user/status/1700000000000000001/likes",
                None,
            ),
            (
                "https://x.com/sample_user/status/1700000000000000001/video/0",
                None,
            ),
            (
                "https://x.com/sample_user/status/1700000000000000001/video/x",
                None,
            ),
            ("https://x.com/sample_user/status/notanid", None),
            ("https://x.com/i/events/1700000000000000001", None),
            ("https://x.com/home", None),
            ("https://x.com/", None),
            // Other hosts, however alike.
            ("https://t.co/AbCdEf", None),
            (
                "https://api.x.com/sample_user/status/1700000000000000001",
                None,
            ),
            ("https://pbs.twimg.com/media/AbCdEf.jpg", None),
            ("https://netflix.com/a/status/1700000000000000001", None),
            ("https://x.com.example/a/status/1700000000000000001", None),
            ("ftp://x.com/a/status/1700000000000000001", None),
        ] {
            assert_eq!(classify(&url(link)), want, "{link}");
        }
    }

    #[test]
    fn text_of_a_post() {
        // The attachment's short link goes, other links are written out, and
        // an `&amp;` next to emoji is decoded.
        let post = json!({"legacy": {
            "full_text": "Rock &amp; roll 🌅🌅 &lt;3\nsee https://t.co/AbCdEfGh99 https://t.co/AbCdEfGh01",
            "entities": {"urls": [
                {"url": "https://t.co/AbCdEfGh99", "expanded_url": "https://example.com/a?b=1&c=2"}
            ]}
        }});
        assert_eq!(
            post_text(&post).as_deref(),
            Some("Rock & roll 🌅🌅 <3\nsee https://example.com/a?b=1&c=2")
        );

        // Only a short link: nothing to say.
        let bare = json!({"legacy": {"full_text": "https://t.co/AbCdEfGh01"}});
        assert_eq!(post_text(&bare), None);
        assert_eq!(post_text(&json!({"legacy": {}})), None);

        // A long post keeps its full text in a note; the short text is cut.
        let long = json!({
            "legacy": {"full_text": "The first words…"},
            "note_tweet": {"note_tweet_results": {"result": {
                "text": "The first words and all the rest https://t.co/AbCdEfGh98",
                "entity_set": {"urls": [
                    {"url": "https://t.co/AbCdEfGh98", "expanded_url": "https://example.com/more"}
                ]}
            }}}
        });
        assert_eq!(
            post_text(&long).as_deref(),
            Some("The first words and all the rest https://example.com/more")
        );
    }

    #[test]
    fn times() {
        for (written, want) in [
            ("Wed May 15 06:53:20 +0000 2024", Some(1_715_756_000)),
            ("Thu Jan 01 00:00:00 +0000 1970", Some(0)),
            ("Tue Feb 29 23:59:59 +0000 2000", Some(951_868_799)),
            ("Tue Mar 21 20:50:14 +0000 2006", Some(1_142_974_214)),
            ("Fri Dec 25 12:00:00 +0000 2026", Some(1_798_200_000)),
            ("Wed May 15 06:53:20 +0100 2024", None),
            ("Wed Mai 15 06:53:20 +0000 2024", None),
            ("Wed May 15 06:53 +0000 2024", None),
            ("2024-05-15T06:53:20Z", None),
            ("", None),
        ] {
            assert_eq!(timestamp(written), want, "{written}");
        }
    }

    #[test]
    fn json_values() {
        assert_eq!(text(&json!("  a  ")), Some("a"));
        assert_eq!(text(&json!("  ")), None);
        assert_eq!(text(&json!(5)), None);
        assert_eq!(number(&json!(2176000)), Some(2_176_000));
        assert_eq!(number(&json!("1280")), Some(1280));
        assert_eq!(number(&json!(-1)), None);
        assert!(link(&json!("https://video.twimg.com/a.mp4")).is_some());
        assert!(link(&json!("card://1700000000000000900")).is_none());
        assert!(link(&json!(null)).is_none());
    }

    /// The first attachment of the post in a sample reply.
    fn first_attachment(reply: &str) -> Value {
        let reply: Value = serde_json::from_str(reply).expect("json");
        reply["data"]["tweetResult"]["result"]["legacy"]["extended_entities"]["media"][0].clone()
    }

    #[test]
    fn formats_of_a_video() {
        let formats = formats(&first_attachment(VIDEO));
        let ids: Vec<&str> = formats.iter().map(|f| f.id.as_str()).collect();
        // The site lists the best file first; we list worst to best.
        assert_eq!(ids, ["hls", "http-288", "http-832", "http-2176"]);

        let hls = &formats[0];
        assert_eq!(hls.protocol, Protocol::Hls);
        assert_eq!(hls.ext, "m3u8");
        assert_eq!((hls.width, hls.height, hls.tbr_kbps), (None, None, None));
        assert!(hls.url.path().ends_with(".m3u8"));

        let best = &formats[3];
        assert_eq!(best.protocol, Protocol::Http);
        assert_eq!(best.kind, FormatKind::Muxed);
        assert_eq!(best.ext, "mp4");
        assert_eq!((best.width, best.height), (Some(728), Some(720)));
        assert_eq!(best.tbr_kbps, Some(2176));
        assert_eq!(best.vcodec.as_deref(), Some("h264"));
        assert!(best.url.path().contains("/728x720/"));
        assert_eq!(
            (formats[1].width, formats[1].height),
            (Some(272), Some(270))
        );
    }

    #[test]
    fn formats_from_odd_variants() {
        // Same bitrate twice: the second is told apart by its frame size; a
        // variant without a link, a second playlist and an exact copy go.
        let item = json!({"type": "video", "video_info": {"variants": [
            {"bitrate": 832000, "content_type": "video/mp4",
             "url": "https://video.twimg.com/ext_tw_video/1/pu/vid/640x360/a.mp4"},
            {"bitrate": 832000, "content_type": "video/mp4",
             "url": "https://video.twimg.com/ext_tw_video/1/pu/vid/hevc/480x270/b.mp4"},
            {"bitrate": 832000, "content_type": "video/mp4",
             "url": "https://video.twimg.com/ext_tw_video/1/pu/vid/hevc/480x270/c.mp4"},
            {"bitrate": 256000, "content_type": "video/mp4"},
            {"content_type": "application/x-mpegURL",
             "url": "https://video.twimg.com/ext_tw_video/1/pu/pl/a.m3u8"},
            {"content_type": "application/x-mpegURL",
             "url": "https://video.twimg.com/ext_tw_video/1/pu/pl/b.m3u8"},
            {"content_type": "application/dash+xml",
             "url": "https://video.twimg.com/ext_tw_video/1/pu/pl/a.mpd"}
        ]}});
        let formats = formats(&item);
        let ids: Vec<&str> = formats.iter().map(|f| f.id.as_str()).collect();
        assert_eq!(ids, ["hls", "dash", "http-832", "http-832-480x270"]);
        assert_eq!(formats[1].protocol, Protocol::Dash);
        assert_eq!(formats[3].vcodec.as_deref(), Some("h265"));
        assert!(formats[0].url.path().ends_with("/a.m3u8"));

        assert!(super::formats(&json!({"type": "video"})).is_empty());
    }

    /// The post in a sample reply.
    fn post_in(reply: &str) -> Value {
        let reply: Value = serde_json::from_str(reply).expect("json");
        reply["data"]["tweetResult"]["result"].clone()
    }

    #[test]
    fn reads_what_a_post_says_about_itself() {
        let post = read_post(&post_in(VIDEO)).expect("post");
        assert_eq!(post.id, "1700000000000000001");
        assert_eq!(
            post.page.as_str(),
            "https://x.com/sample_creator/status/1700000000000000001"
        );
        // Trailing hashtags and the attachment's short link are not title.
        assert_eq!(post.title, "Morning walk by the lagoon & back 🌅🌅");
        assert_eq!(
            post.description.as_deref(),
            Some("Morning walk by the lagoon & back 🌅🌅 #walk #lagoon")
        );
        assert_eq!(post.timestamp, Some(1_715_756_000));
        let uploader = post.uploader.expect("uploader");
        assert_eq!(uploader.name, "Sample Creator");
        assert_eq!(uploader.id.as_deref(), Some("sample_creator"));
        assert_eq!(
            uploader.url.as_ref().map(Url::as_str),
            Some("https://x.com/sample_creator")
        );
        assert_eq!(post.attachments.len(), 1);
    }

    #[test]
    fn a_post_with_little_to_say() {
        // No words: the title names who posted.
        let wordless = json!({
            "rest_id": "1700000000000000003",
            "core": {"user_results": {"result": {"legacy": {
                "name": "Sample Creator", "screen_name": "sample_creator"
            }}}},
            "legacy": {"full_text": "https://t.co/AbCdEfGh03"}
        });
        let post = read_post(&wordless).expect("post");
        assert_eq!(post.title, "Sample Creator on X");
        assert_eq!(post.description, None);
        assert_eq!(post.timestamp, None);
        assert!(post.attachments.is_empty());

        // Nobody named either: the link still works without a handle.
        let anonymous = json!({"legacy": {"id_str": "1700000000000000003"}});
        let post = read_post(&anonymous).expect("post");
        assert_eq!(post.title, "X post 1700000000000000003");
        assert_eq!(
            post.page.as_str(),
            "https://x.com/i/status/1700000000000000003"
        );
        assert!(post.uploader.is_none());

        let err = read_post(&json!({"legacy": {}})).expect_err("no id");
        assert!(matches!(err, ExtractError::Parse { .. }), "{err}");
    }
}
