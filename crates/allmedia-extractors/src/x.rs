//! Posts on X (x.com, twitter.com). See `docs/extractors/x.md`.

use std::time::Duration;

use allmedia_extract::{
    BoxFuture, ExtractCx, ExtractError, Extraction, Extractor, PatchSet, Url, host_matches,
    manifest::no_sound,
    types::{
        Author, FileInfo, Format, FormatKind, MediaInfo, Playlist, PlaylistEntry, Protocol,
        Thumbnail,
    },
    util::{
        TITLE_CHARS, ext_from_mime, ext_from_url, link, month_number, new_format, new_media,
        number, small_number, title_from_text, unix_time,
    },
};
use allmedia_net::{
    Method, Net, SendOptions,
    header::{ACCEPT_ENCODING, CONTENT_LENGTH, CONTENT_TYPE},
};
use serde_json::Value;
use tokio::{task::JoinSet, time::timeout};
use tracing::debug;

use crate::{items, names::x as name, streams};

const ID: &str = "x";

/// Defaults for values kept in the [`PatchSet`].
///
/// The web app asks its API as a guest: it trades the token every visitor's
/// page carries for a guest token, then sends both with a query that is
/// known to the server by an id. All of it changes without notice.
const API_BASE: &str = "https://api.x.com";
const GUEST_PATH: &str = "/1.1/guest/activate.json";
/// The same for every visitor: the page of a signed-out reader carries it in
/// plain sight. It names the web app, not an account.
const BEARER: &str = "AAAAAAAAAAAAAAAAAAAAANRILgAAAAAAnNwIzUejRCOuH5E6I8xnZz4puTs%3D1Zv7ttfk8LF81IUq16cHjhLTvJu4FA33AGWWjCpTnA";
const QUERY_ID: &str = "2ICDjqPd81tulZcYrtpTuQ";
const OPERATION: &str = "TweetResultByRestId";
/// `{id}` stands for the post id.
const VARIABLES: &str =
    r#"{"tweetId":"{id}","withCommunity":false,"includePromotedContent":false,"withVoice":false}"#;
/// The server rejects the query unless every switch it expects is named.
const FEATURES: &str = concat!(
    r#"{"creator_subscriptions_tweet_preview_api_enabled":true,"#,
    r#""tweetypie_unmention_optimization_enabled":true,"#,
    r#""responsive_web_edit_tweet_api_enabled":true,"#,
    r#""graphql_is_translatable_rweb_tweet_is_translatable_enabled":true,"#,
    r#""view_counts_everywhere_api_enabled":true,"#,
    r#""longform_notetweets_consumption_enabled":true,"#,
    r#""responsive_web_twitter_article_tweet_consumption_enabled":false,"#,
    r#""tweet_awards_web_tipping_enabled":false,"#,
    r#""freedom_of_speech_not_reach_fetch_enabled":true,"#,
    r#""standardized_nudges_misinfo":true,"#,
    r#""tweet_with_visibility_results_prefer_gql_limited_actions_policy_enabled":true,"#,
    r#""longform_notetweets_rich_text_read_enabled":true,"#,
    r#""longform_notetweets_inline_media_enabled":true,"#,
    r#""responsive_web_graphql_exclude_directive_enabled":true,"#,
    r#""verified_phone_label_enabled":false,"#,
    r#""responsive_web_media_download_video_enabled":false,"#,
    r#""responsive_web_graphql_skip_user_profile_image_extensions_enabled":false,"#,
    r#""responsive_web_graphql_timeline_navigation_enabled":true,"#,
    r#""responsive_web_enhance_cards_enabled":false}"#,
);
const FIELD_TOGGLES: &str = r#"{"withArticleRichContentState":false}"#;
const PICTURE_SIZE: &str = "orig";

/// How long asking for the sizes of a post's files may take, all together. The
/// post is known by then and can be downloaded without them.
const SIZES_WAIT: Duration = Duration::from_secs(3);
/// How many files are asked for their size at the same time.
const SIZES_AT_ONCE: usize = 6;
/// Of a post with more videos than this, only the first ones are asked.
const SIZED_VIDEOS: usize = 4;

/// Where posts and profiles live.
const SITE: &str = "https://x.com";

/// What `NotSupported` says for the live kinds.
const LIVE_KINDS: &str = "X broadcasts and Spaces";
/// And for the page of an account.
const PROFILES: &str = "X profiles";

/// First path segments that are pages of the site, not accounts.
const NOT_USERS: &[&str] = &[
    "about",
    "account",
    "bookmarks",
    "communities",
    "compose",
    "download",
    "explore",
    "hashtag",
    "home",
    "i",
    "intent",
    "jobs",
    "login",
    "logout",
    "messages",
    "notifications",
    "premium",
    "privacy",
    "search",
    "settings",
    "share",
    "signup",
    "tos",
];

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
    /// The page of an account, or one of its tabs.
    Profile,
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
        [user]
        | [
            user,
            "with_replies" | "media" | "likes" | "highlights" | "articles",
        ] if is_handle(user) => Some(Link::Profile),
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

/// An account's name in a link. The site allows 15 characters.
fn is_handle(s: &str) -> bool {
    is_word(s) && s.len() <= 15 && !NOT_USERS.contains(&s.to_ascii_lowercase().as_str())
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

    fn refuses(&self, url: &Url) -> bool {
        matches!(classify(url), Some(Link::Live | Link::Profile))
    }

    fn extract<'a>(
        &'a self,
        cx: &'a ExtractCx,
        url: &'a Url,
    ) -> BoxFuture<'a, Result<Extraction, ExtractError>> {
        Box::pin(async move {
            match classify(url) {
                Some(Link::Post { id, item }) => {
                    let reply = fetch(cx, &id).await?;
                    let found = from_json(&reply, item, cx.patches())?;
                    let mut found = streams::open(cx, found).await?;
                    ask_sizes(cx.net(), &mut found).await;
                    Ok(found)
                }
                Some(Link::Live) => Err(ExtractError::NotSupported(LIVE_KINDS)),
                Some(Link::Profile) => Err(ExtractError::NotSupported(PROFILES)),
                None => Err(ExtractError::Unsupported(url.clone())),
            }
        })
    }
}

/// Asks the site for a post the way its web app does for a signed-out
/// visitor: one request for a guest token, one for the post.
async fn fetch(cx: &ExtractCx, id: &str) -> Result<Value, ExtractError> {
    let patches = cx.patches();
    let authorization = format!("Bearer {}", patches.str(ID, name::bearer, BEARER));
    let response = cx
        .post(
            &guest_url(patches)?,
            &[("Authorization", &authorization)],
            "",
        )
        .await
        .map_err(turned_away)?;
    let (_, body) = cx.read_text(response).await?;
    let guest: Value = serde_json::from_str(&body)
        .map_err(|e| ExtractError::parse(ID, format!("guest token reply: {e}")))?;
    let guest = text(&guest["guest_token"])
        .map(str::to_owned)
        .or_else(|| number(&guest["guest_token"]).map(|n| n.to_string()))
        .ok_or_else(|| ExtractError::parse(ID, "no guest token in the reply"))?;
    cx.get_json(
        ID,
        &query_url(patches, id)?,
        &[("Authorization", &authorization), ("x-guest-token", &guest)],
    )
    .await
    .map_err(turned_away)
}

/// What a refusal by the API means. Its replies to refused requests cannot
/// be read, so the status has to do.
fn turned_away(error: ExtractError) -> ExtractError {
    match error.http_status() {
        Some(429) => ExtractError::RateLimited,
        // Guests are not let in.
        Some(401 | 403) => ExtractError::LoginRequired,
        // The server no longer knows the query, or wants it written otherwise.
        Some(status @ (400 | 404 | 422)) => {
            ExtractError::parse(ID, format!("the API answered HTTP {status}"))
        }
        _ => error,
    }
}

/// Puts the real sizes on the MP4 files in `found`. The site says only a
/// bitrate for each, and a file can be a third of what that comes to. Where the
/// server doesn't tell in time, that stays the estimate.
async fn ask_sizes(net: &Net, found: &mut Extraction) {
    let videos: Vec<&mut MediaInfo> = match found {
        Extraction::Media(info) => vec![info],
        Extraction::Playlist(list) => {
            let videos = list.entries.iter_mut().filter_map(|entry| match entry {
                PlaylistEntry::Media(info) => Some(&mut **info),
                _ => None,
            });
            videos.take(SIZED_VIDEOS).collect()
        }
        _ => return,
    };
    let formats = videos.into_iter().flat_map(|info| &mut info.formats);
    let mut files: Vec<&mut Format> = formats
        .filter(|f| f.protocol == Protocol::Http && f.filesize.is_none())
        .collect();
    let links: Vec<Url> = files.iter().map(|f| f.url.clone()).collect();
    let mut links = links.into_iter().enumerate();

    let asking = async {
        // What still runs when the time is up ends with this.
        let mut running = JoinSet::new();
        loop {
            while running.len() < SIZES_AT_ONCE
                && let Some((place, url)) = links.next()
            {
                let net = net.clone();
                running.spawn(async move { (place, size_of(&net, url).await) });
            }
            match running.join_next().await {
                Some(Ok((place, size))) => files[place].filesize = size,
                Some(Err(_)) => {}
                None => break,
            }
        }
    };
    if timeout(SIZES_WAIT, asking).await.is_err() {
        debug!("no time left to ask for the sizes of this post's files");
    }
}

/// The length of the file at `url`, if its server tells it without sending the
/// file.
///
/// The server has the files for everybody. So this goes to the client below
/// [`ExtractCx`], which would add the user's cookies, and would ask again after
/// a failure: that is not worth it here.
async fn size_of(net: &Net, url: Url) -> Option<u64> {
    let request = net
        .request(Method::HEAD, url)
        // The length of the file, and not of a packed one.
        .header(ACCEPT_ENCODING, "identity");
    let reply = net
        .send_with(request.build().ok()?, &SendOptions::new().once())
        .await;
    let reply = match reply {
        Ok(reply) => reply,
        Err(error) => {
            debug!(%error, "the size of a file of the post is not known");
            return None;
        }
    };
    let text = |name| reply.headers().get(name)?.to_str().ok();
    // A page that stands in for the file has a length too.
    if text(CONTENT_TYPE).is_some_and(|kind| kind.trim_start().starts_with("text/")) {
        return None;
    }
    let length = text(CONTENT_LENGTH)?.trim().parse().ok()?;
    (length > 0).then_some(length)
}

/// Where to ask for a guest token.
fn guest_url(patches: &PatchSet) -> Result<Url, ExtractError> {
    let base = patches
        .str(ID, name::api_base, API_BASE)
        .trim_end_matches('/');
    let path = patches.str(ID, name::guest_path, GUEST_PATH);
    Url::parse(&format!("{base}{path}"))
        .map_err(|_| ExtractError::parse(ID, "the guest token address is not a link"))
}

/// The query for one post, as the web app sends it.
fn query_url(patches: &PatchSet, id: &str) -> Result<Url, ExtractError> {
    let base = patches
        .str(ID, name::api_base, API_BASE)
        .trim_end_matches('/');
    let query_id = patches.str(ID, name::query_id, QUERY_ID);
    let operation = patches.str(ID, name::operation, OPERATION);
    let mut url = Url::parse(&format!("{base}/graphql/{query_id}/{operation}"))
        .map_err(|_| ExtractError::parse(ID, "the post query address is not a link"))?;
    url.query_pairs_mut()
        .append_pair(
            "variables",
            &patches
                .str(ID, name::variables, VARIABLES)
                .replace("{id}", id),
        )
        .append_pair("features", patches.str(ID, name::features, FEATURES))
        .append_pair(
            "fieldToggles",
            patches.str(ID, name::field_toggles, FIELD_TOGGLES),
        );
    Ok(url)
}

/// Reads the reply to the post query. No I/O. `pick` is the attachment a
/// `/video/<n>` or `/photo/<n>` link asks for.
fn from_json(
    reply: &Value,
    pick: Option<usize>,
    patches: &PatchSet,
) -> Result<Extraction, ExtractError> {
    let result = &reply["data"]["tweetResult"]["result"];
    if !result.is_object() {
        return Err(no_post(reply));
    }
    let mut post = visible(result)?;
    // A repost carries the original inside, and that is the post to read:
    // its words and its author, not "RT @..." and whoever passed it on.
    if let Ok(original) = visible(&post["legacy"]["retweeted_status_result"]["result"]) {
        post = original;
    }
    let mut found = read_post(post)?;
    if found.attachments.is_empty() {
        // Nothing of its own: a quoted post's media is what the reader sees.
        if let Ok(quoted) = visible(&post["quoted_status_result"]["result"])
            && let Ok(quoted) = read_post(quoted)
            && !quoted.attachments.is_empty()
        {
            found = quoted;
        }
    }
    if found.attachments.is_empty()
        && let Some(elsewhere) = card_hand_off(post)
    {
        return elsewhere;
    }
    hand_back(found, pick, patches)
}

/// The post inside a result, or why there is none to read.
fn visible(result: &Value) -> Result<&Value, ExtractError> {
    match result["__typename"].as_str() {
        // The post, wrapped with a note on what a reader may do to it.
        Some("TweetWithVisibilityResults") if result["tweet"].is_object() => Ok(&result["tweet"]),
        Some("TweetTombstone") => Err(tombstone(result)),
        Some("TweetUnavailable") => Err(unavailable(text(&result["reason"]))),
        Some("Tweet") | None if result["legacy"].is_object() => Ok(result),
        _ if result["tombstone"].is_object() => Err(tombstone(result)),
        kind => Err(ExtractError::parse(
            ID,
            format!("a result of kind {}", kind.unwrap_or("unknown")),
        )),
    }
}

/// A tombstone stands where a post cannot be shown. To a signed-out reader
/// the site sends it without words for a post that exists but is only shown
/// after signing in (an age-restricted one); a post that is gone has no
/// result at all. With words, the words say why.
fn tombstone(result: &Value) -> ExtractError {
    let Some(words) = text(&result["tombstone"]["text"]["text"]) else {
        return ExtractError::LoginRequired;
    };
    let lower = words.to_lowercase();
    let says = |any: &[&str]| any.iter().any(|w| lower.contains(w));
    if says(&["age-restricted", "adult content", "log in", "sign in"]) {
        ExtractError::LoginRequired
    } else if says(&["withheld", "country"]) {
        ExtractError::GeoBlocked
    } else if says(&[
        "deleted",
        "suspended",
        "no longer exists",
        "unavailable",
        "doesn\u{2019}t exist",
        "doesn't exist",
        "limits who can view",
    ]) {
        ExtractError::NotFound
    } else {
        ExtractError::Refused(site_words(words))
    }
}

/// Why the site says a post is unavailable.
fn unavailable(reason: Option<&str>) -> ExtractError {
    let Some(reason) = reason else {
        return ExtractError::NotFound;
    };
    let lower = reason.to_ascii_lowercase();
    if lower.starts_with("nsfw") || lower.starts_with("age") {
        ExtractError::LoginRequired
    } else if lower.contains("withheld") || lower.contains("geo") {
        ExtractError::GeoBlocked
    } else if ["suspended", "protected", "deleted", "deactivated"]
        .iter()
        .any(|gone| lower.contains(gone))
    {
        ExtractError::NotFound
    } else {
        ExtractError::Refused(format!("the post is unavailable ({reason})"))
    }
}

/// The reply holds no post. An empty result is the site's answer for a post
/// that was deleted or never existed; otherwise it may say what went wrong.
fn no_post(reply: &Value) -> ExtractError {
    let errors: Vec<&Value> = reply["errors"].as_array().into_iter().flatten().collect();
    let messages: Vec<&str> = errors.iter().filter_map(|e| text(&e["message"])).collect();
    let lower = messages.join(" ").to_lowercase();
    if errors.iter().any(|e| number(&e["code"]) == Some(88)) || lower.contains("rate limit") {
        ExtractError::RateLimited
    } else if lower.contains("not authorized") || lower.contains("authenticat") {
        ExtractError::LoginRequired
    } else if let Some(first) = messages.first() {
        ExtractError::Refused(site_words(first))
    } else if reply["data"]["tweetResult"].is_object() {
        ExtractError::NotFound
    } else {
        ExtractError::parse(ID, "no post in the reply")
    }
}

/// The site's own words for a refusal, without the link text that follows
/// them and without a full stop.
fn site_words(words: &str) -> String {
    let words = words.trim();
    let words = words.strip_suffix("Learn more").unwrap_or(words).trim();
    words.strip_suffix('.').unwrap_or(words).to_owned()
}

/// What the post's attachments come to.
fn hand_back(
    post: Post,
    pick: Option<usize>,
    patches: &PatchSet,
) -> Result<Extraction, ExtractError> {
    // A number past the end picks nothing: the whole post is handed back.
    let pick = pick.filter(|n| *n <= post.attachments.len());
    let mut found: Vec<Attachment> = (1..)
        .zip(&post.attachments)
        .filter(|(n, _)| pick.is_none_or(|picked| picked == *n))
        .filter_map(|(n, item)| attachment(&post, item, n, patches))
        .collect();
    if found.len() > 1 {
        let entries = found.into_iter().map(|found| match found {
            Attachment::Video(info) => PlaylistEntry::Media(info),
            Attachment::Picture(file) => PlaylistEntry::link(file.url),
        });
        let mut entries: Vec<_> = entries.collect();
        items::tell_apart(&mut entries);
        return Ok(Extraction::Playlist(Playlist {
            extractor: ID.to_owned(),
            id: post.id,
            title: Some(post.title),
            webpage_url: post.page,
            entries,
            left_out: vec![],
        }));
    }
    match found.pop() {
        Some(Attachment::Video(info)) => Ok(Extraction::Media(info)),
        Some(Attachment::Picture(file)) => Ok(Extraction::File(file)),
        // Nothing to fetch. The site may say why on the attachment itself.
        None => Err(post
            .attachments
            .iter()
            .find_map(held_back)
            .unwrap_or(ExtractError::NoMedia(post.page))),
    }
}

/// Why the site holds an attachment back, if it says so.
fn held_back(item: &Value) -> Option<ExtractError> {
    let availability = &item["ext_media_availability"];
    let status = text(&availability["status"])?;
    if status.eq_ignore_ascii_case("available") {
        return None;
    }
    let reason = text(&availability["reason"]).unwrap_or(status);
    let lower = reason.to_ascii_lowercase();
    Some(if lower.contains("geo") || lower.contains("country") {
        ExtractError::GeoBlocked
    } else if lower.contains("dmca") || lower.contains("copyright") {
        ExtractError::Refused("the media was removed after a copyright claim".to_owned())
    } else {
        ExtractError::Refused(format!("the media is unavailable ({reason})"))
    })
}

/// One attachment, ready to hand back.
enum Attachment {
    Video(Box<MediaInfo>),
    Picture(Box<FileInfo>),
}

/// The post's `n`-th attachment (counted from 1) as something to download.
/// `None` for a kind we do not know, or one with nothing to fetch.
fn attachment(post: &Post, item: &Value, n: usize, patches: &PatchSet) -> Option<Attachment> {
    // In a post with several attachments each gets the site's own number in
    // its title, which is also how its link picks it.
    let several = post.attachments.len() > 1;
    let numbered = |kind: &str| {
        if !several {
            return (post.title.clone(), post.page.clone());
        }
        let page = Url::parse(&format!("{}/{kind}/{n}", post.page)).unwrap_or(post.page.clone());
        (format!("{} ({n})", post.title), page)
    };
    match item["type"].as_str()? {
        kind @ ("video" | "animated_gif") => {
            let formats = formats(item);
            if formats.is_empty() {
                return None;
            }
            // The site numbers a GIF as a photo.
            let (title, page) = numbered(if kind == "video" { "video" } else { "photo" });
            let id = items::id(&post.id, media_id(item), &formats);
            let mut info = new_media(ID, id, title, page, formats);
            info.description = post.description.clone();
            info.timestamp = post.timestamp;
            info.uploader = post.uploader.clone();
            info.duration_ms = number(&item["video_info"]["duration_millis"]);
            info.thumbnails = thumbnail(item).into_iter().collect();
            Some(Attachment::Video(Box::new(info)))
        }
        "photo" => {
            // The picture as it was uploaded, under the site's name for it.
            let mut url = link(&item["media_url_https"])?;
            let name = url.path_segments()?.next_back()?.to_owned();
            if name.is_empty() {
                return None;
            }
            url.query_pairs_mut()
                .append_pair("name", patches.str(ID, name::picture_size, PICTURE_SIZE));
            let (_, page) = numbered("photo");
            Some(Attachment::Picture(Box::new(FileInfo::new(
                ID, name, url, page,
            ))))
        }
        _ => None,
    }
}

/// The site's own id for an attachment. `media_key` has it behind a number
/// for the kind, as in `7_1790637656616943991`.
fn media_id(item: &Value) -> Option<&str> {
    let key = || text(&item["media_key"])?.rsplit('_').next();
    text(&item["id_str"]).or_else(key)
}

/// The attachment's still picture. Asked for without a size the site sends
/// its "medium" one.
fn thumbnail(item: &Value) -> Option<Thumbnail> {
    let medium = &item["sizes"]["medium"];
    Some(Thumbnail {
        url: link(&item["media_url_https"])?,
        width: small_number(&medium["w"]),
        height: small_number(&medium["h"]),
    })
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

/// The post's own pictures, videos and GIFs, or the videos of its card.
fn attachments(post: &Value) -> Vec<Value> {
    let legacy = &post["legacy"];
    [
        &legacy["extended_entities"]["media"],
        &legacy["entities"]["media"],
    ]
    .into_iter()
    .find_map(|list| list.as_array().filter(|list| !list.is_empty()))
    .cloned()
    .unwrap_or_else(|| card_videos(post))
}

/// The card under a post (a link preview, a player, a broadcast): its kind
/// and its values.
fn card(post: &Value) -> Option<(&str, &Value)> {
    let card = &post["card"]["legacy"];
    // Some kinds carry a number in front: `745291183405076480:broadcast`.
    let kind = text(&card["name"])?.rsplit(':').next()?;
    Some((kind, &card["binding_values"]))
}

/// One text value of a card.
fn card_value<'a>(values: &'a Value, key: &str) -> Option<&'a str> {
    values
        .as_array()?
        .iter()
        .find(|value| value["key"].as_str() == Some(key))
        .and_then(|value| text(&value["value"]["string_value"]))
}

/// Where a card sends a post that has no media of the site's own.
fn card_hand_off(post: &Value) -> Option<Result<Extraction, ExtractError>> {
    let (kind, values) = card(post)?;
    match kind {
        // Another site's player: that site's extractor takes it from here.
        "player" => {
            let player = Url::parse(card_value(values, "player_url")?).ok()?;
            matches!(player.scheme(), "http" | "https").then(|| Ok(Extraction::Redirect(player)))
        }
        // A broadcast or a Space shown under the post.
        "broadcast" | "periscope_broadcast" | "audiospace" => {
            Some(Err(ExtractError::NotSupported(LIVE_KINDS)))
        }
        _ => None,
    }
}

/// Videos that sit in a card instead of being attached, as in posts made
/// with the site's advertising tools. The card describes itself in JSON
/// kept as text; its media have the shape of attachments.
fn card_videos(post: &Value) -> Vec<Value> {
    let Some(("unified_card", values)) = card(post) else {
        return Vec::new();
    };
    let Some(inner) = card_value(values, "unified_card")
        .and_then(|json| serde_json::from_str::<Value>(json).ok())
    else {
        return Vec::new();
    };
    let mut videos: Vec<(&String, &Value)> = inner["media_entities"]
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(_, media)| matches!(media["type"].as_str(), Some("video" | "animated_gif")))
        .collect();
    // By the site's key for each, so the numbering never depends on the
    // order they happen to be written in.
    videos.sort_by_key(|(key, _)| key.as_str());
    videos.into_iter().map(|(_, media)| media.clone()).collect()
}

/// The formats of one video or GIF attachment: the streams, which are opened
/// later, then the MP4 files by bitrate.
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
                    note: no_sound(kind),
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
            note: no_sound(kind),
            ..new_format(id, url, &ext)
        });
    }
    // A lone file with no frame size in its link (a GIF) is the size the
    // attachment says it is.
    if let [only] = files.as_mut_slice()
        && only.width.is_none()
    {
        let original = &item["original_info"];
        only.width = small_number(&original["width"]);
        only.height = small_number(&original["height"]);
    }
    files.sort_by_key(|f| f.tbr_kbps.unwrap_or(0));
    streams.extend(files);
    streams
}

/// Width and height as the file links carry them: `.../vid/avc1/728x720/...`.
fn frame_in_link(url: &Url) -> Option<(u32, u32)> {
    url.path_segments()?.find_map(|segment| {
        let (w, h) = segment.split_once('x')?;
        Some((w.parse().ok()?, h.parse().ok()?))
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
    // `&amp;` last, so that an escaped `&lt;` (`&amp;lt;`) stays text.
    s.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

/// `Wed May 15 06:53:20 +0000 2024`, the site's way of writing when a post
/// was made, as Unix seconds. It is always in UTC.
fn timestamp(created_at: &str) -> Option<i64> {
    let parts: Vec<&str> = created_at.split_whitespace().collect();
    let [_weekday, month, day, clock, "+0000", year] = parts.as_slice() else {
        return None;
    };
    let month = month_number(month)?;
    let day = day.parse().ok()?;
    let year = year.parse().ok()?;
    let clock: Vec<i64> = clock.split(':').filter_map(|n| n.parse().ok()).collect();
    let [hour, minute, second] = *clock.as_slice() else {
        return None;
    };
    unix_time((year, month, day), (hour, minute, second))
}

/// A string with something in it.
fn text(v: &Value) -> Option<&str> {
    v.as_str().map(str::trim).filter(|s| !s.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use allmedia_extract::types::Protocol;
    use serde_json::json;

    const CARD_BROADCAST: &str = include_str!("../tests/fixtures/x-card-broadcast.json");
    const CARD_PLAYER: &str = include_str!("../tests/fixtures/x-card-player.json");
    const CARD_VIDEO: &str = include_str!("../tests/fixtures/x-card-video.json");
    const GIF: &str = include_str!("../tests/fixtures/x-gif.json");
    const MIXED: &str = include_str!("../tests/fixtures/x-mixed.json");
    const PICTURE: &str = include_str!("../tests/fixtures/x-picture.json");
    const PICTURES: &str = include_str!("../tests/fixtures/x-pictures.json");
    const GONE: &str = include_str!("../tests/fixtures/x-gone.json");
    const QUOTED: &str = include_str!("../tests/fixtures/x-quoted.json");
    const REPOST: &str = include_str!("../tests/fixtures/x-repost.json");
    const SIGN_IN: &str = include_str!("../tests/fixtures/x-sign-in.json");
    const SUSPENDED: &str = include_str!("../tests/fixtures/x-suspended.json");
    const TOMBSTONE: &str = include_str!("../tests/fixtures/x-tombstone.json");
    const VIDEO: &str = include_str!("../tests/fixtures/x-video.json");
    const VIDEOS: &str = include_str!("../tests/fixtures/x-videos.json");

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
            ("https://x.com/sample_user", Some(Link::Profile)),
            (
                "https://twitter.com/sample_user/?lang=en",
                Some(Link::Profile),
            ),
            ("https://x.com/sample_user/media", Some(Link::Profile)),
            // The site's own pages and pages about a post are neither.
            ("https://x.com/sample_user/lists", None),
            ("https://x.com/explore", None),
            ("https://x.com/Settings", None),
            ("https://x.com/premium", None),
            ("https://x.com/favicon.ico", None),
            ("https://x.com/a_name_too_long_for_x", None),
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

    /// On a clock that stands still while there is something to do.
    #[tokio::test(start_paused = true)]
    async fn a_server_that_never_answers_costs_the_limit_and_no_more() {
        use allmedia_net::NetConfig;
        use tokio::{net::TcpListener, time::Instant};

        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let base = format!("http://{}", listener.local_addr().expect("address"));
        let silent = tokio::spawn(async move {
            let mut open = Vec::new();
            loop {
                open.push(listener.accept().await.expect("connection"));
            }
        });
        // With the app's own patience for a server, which is longer.
        let net = Net::new(&NetConfig::default()).expect("net");
        for post in [VIDEO, VIDEOS] {
            let reply = post.replace("https://video.twimg.com", &base);
            let mut found = parse(&reply, None).expect("post");
            let before = found.clone();
            let start = Instant::now();
            ask_sizes(&net, &mut found).await;
            assert_eq!(start.elapsed(), SIZES_WAIT);
            assert_eq!(found, before);
        }
        silent.abort();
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

        // Somebody writing about HTML: what they typed comes back.
        let typed = json!({"legacy": {"full_text": "use &amp;lt; for &lt; &quot;"}});
        assert_eq!(post_text(&typed).as_deref(), Some("use &lt; for < &quot;"));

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

    fn parse(reply: &str, pick: Option<usize>) -> Result<Extraction, ExtractError> {
        from_json(
            &serde_json::from_str(reply).expect("json"),
            pick,
            &PatchSet::new(),
        )
    }

    #[test]
    fn one_video() {
        let Extraction::Media(info) = parse(VIDEO, None).expect("extraction") else {
            panic!("expected media");
        };
        assert_eq!(info.extractor, "x");
        assert_eq!(info.id, "1700000000000000001-1700000000000000101");
        assert_eq!(info.title, "Morning walk by the lagoon & back 🌅🌅");
        assert_eq!(
            info.webpage_url.as_str(),
            "https://x.com/sample_creator/status/1700000000000000001"
        );
        assert_eq!(info.duration_ms, Some(15_488));
        assert_eq!(info.timestamp, Some(1_715_756_000));
        assert_eq!(
            info.uploader.as_ref().map(|u| u.name.as_str()),
            Some("Sample Creator")
        );
        let thumbnail = info.best_thumbnail().expect("thumbnail");
        assert!(thumbnail.url.path().ends_with(".jpg"));
        assert_eq!((thumbnail.width, thumbnail.height), (Some(728), Some(720)));
        // The file links need no cookie and no Referer.
        assert!(info.http_headers.is_empty());
        assert!(!info.drm && !info.is_live);

        let ids: Vec<&str> = info.formats.iter().map(|f| f.id.as_str()).collect();
        assert_eq!(ids, ["hls", "http-288", "http-832", "http-2176"]);

        // The only attachment is number 1; a number past the end changes nothing.
        assert_eq!(
            parse(VIDEO, Some(1)).expect("picked"),
            Extraction::Media(info.clone())
        );
        assert_eq!(
            parse(VIDEO, Some(7)).expect("past the end"),
            Extraction::Media(info)
        );
    }

    #[test]
    fn format_ids_do_not_change_between_readings() {
        // The site lists the files in no fixed order; the ids and the order
        // we hand back must not depend on it.
        let mut shuffled: Value = serde_json::from_str(VIDEO).expect("json");
        let variants = &mut shuffled["data"]["tweetResult"]["result"]["legacy"]["extended_entities"]
            ["media"][0]["video_info"]["variants"];
        variants.as_array_mut().expect("variants").reverse();

        let ids = |extraction: Extraction| match extraction {
            Extraction::Media(info) => info
                .formats
                .iter()
                .map(|f| (f.id.clone(), f.url.clone()))
                .collect::<Vec<_>>(),
            other => panic!("expected media, got {other:?}"),
        };
        let first = ids(parse(VIDEO, None).expect("first"));
        assert_eq!(first, ids(parse(VIDEO, None).expect("again")));
        assert_eq!(
            first,
            ids(from_json(&shuffled, None, &PatchSet::new()).expect("shuffled"))
        );
    }

    #[test]
    fn several_videos() {
        let Extraction::Playlist(list) = parse(VIDEOS, None).expect("extraction") else {
            panic!("expected a playlist");
        };
        assert_eq!(list.extractor, "x");
        assert_eq!(list.id, "1700000000000000002");
        assert_eq!(list.title.as_deref(), Some("Before and after"));
        assert_eq!(
            list.webpage_url.as_str(),
            "https://x.com/sample_creator/status/1700000000000000002"
        );
        let videos: Vec<&MediaInfo> = list
            .entries
            .iter()
            .map(|entry| match entry {
                PlaylistEntry::Media(info) => &**info,
                other => panic!("expected media, got {other:?}"),
            })
            .collect();
        // Each is known by the site's id for it and named after its number,
        // and its page is the link that picks it.
        let ids: Vec<&str> = videos.iter().map(|v| v.id.as_str()).collect();
        assert_eq!(
            ids,
            [
                "1700000000000000002-1700000000000000201",
                "1700000000000000002-1700000000000000202"
            ]
        );
        assert_eq!(videos[0].title, "Before and after (1)");
        assert_eq!(videos[1].title, "Before and after (2)");
        assert_eq!(
            videos[1].webpage_url.as_str(),
            "https://x.com/sample_creator/status/1700000000000000002/video/2"
        );
        assert_eq!(videos[0].duration_ms, Some(113_490));
        assert_eq!(videos[1].duration_ms, Some(102_226));
        assert_ne!(videos[0].formats[3].url, videos[1].formats[3].url);
        for video in &videos {
            let ids: Vec<&str> = video.formats.iter().map(|f| f.id.as_str()).collect();
            assert_eq!(ids, ["hls", "http-632", "http-950", "http-2176"]);
            assert_eq!(
                (video.formats[3].width, video.formats[3].height),
                (Some(720), Some(1280))
            );
        }

        // A link with /video/2 picks the second one, under the same id.
        let Extraction::Media(second) = parse(VIDEOS, Some(2)).expect("picked") else {
            panic!("expected media");
        };
        assert_eq!(&*second, videos[1]);
        assert_eq!(
            classify(&second.webpage_url),
            post_link("1700000000000000002", Some(2))
        );

        // A post without words still gives each video a title to print.
        let mut wordless: Value = serde_json::from_str(VIDEOS).expect("json");
        wordless["data"]["tweetResult"]["result"]["legacy"]["full_text"] = "".into();
        let Extraction::Playlist(titled) = parse(&wordless.to_string(), None).expect("wordless")
        else {
            panic!("expected a playlist");
        };
        let titles: Vec<&str> = titled
            .entries
            .iter()
            .filter_map(|entry| match entry {
                PlaylistEntry::Media(info) => Some(info.title.as_str()),
                PlaylistEntry::Url { .. } => None,
            })
            .collect();
        assert_eq!(
            titles,
            ["Sample Creator on X (1)", "Sample Creator on X (2)"]
        );

        // A number past the end hands back the whole post.
        assert_eq!(
            parse(VIDEOS, Some(3)).expect("past the end"),
            Extraction::Playlist(list)
        );
    }

    #[test]
    fn a_video_keeps_its_id_when_others_come_and_go() {
        let example: Value = serde_json::from_str(VIDEOS).expect("json");
        let media = "/data/tweetResult/result/legacy/extended_entities/media";
        // The post with these videos, without some of the fields that say
        // which is which: the title and the id of each.
        let read = |numbers: &[u32], missing: &[&str]| -> Vec<(String, String)> {
            let mut reply = example.clone();
            let list = reply.pointer_mut(media).expect("the attachments");
            let videos = numbers.iter().map(|n| {
                let mut video = list[0].clone();
                video["id_str"] = format!("90{n}").into();
                video["media_key"] = format!("7_90{n}").into();
                for field in missing {
                    video[*field] = Value::Null;
                }
                let link = format!("https://video.example/{n}/a.mp4?tag=14");
                video["video_info"]["variants"] = serde_json::json!([
                    { "content_type": "video/mp4", "bitrate": 832_000, "url": link }
                ]);
                video
            });
            *list = videos.collect();
            let entries = match from_json(&reply, None, &PatchSet::new()).expect("post") {
                Extraction::Media(only) => vec![PlaylistEntry::Media(only)],
                Extraction::Playlist(list) => list.entries,
                other => panic!("{other:?}"),
            };
            let videos = entries.into_iter().map(|entry| match entry {
                PlaylistEntry::Media(info) => (info.formats[0].url.path().to_owned(), info.id),
                other => panic!("{other:?}"),
            });
            videos.collect()
        };
        for missing in [&[][..], &["id_str"], &["id_str", "media_key"]] {
            let before = read(&[11, 12, 13, 14], missing);
            // One is new in front, and one is gone.
            let after = read(&[10, 11, 13, 14], missing);
            assert_eq!(after[1..], [&before[..1], &before[2..]].concat());
            assert!(before.iter().all(|(_, id)| *id != after[0].1));
            // Also the last one that is left.
            assert_eq!(read(&[13], missing), before[2..3]);
            for read in [before, after] {
                let ids: std::collections::HashSet<_> = read.iter().map(|(_, id)| id).collect();
                assert_eq!(ids.len(), 4, "{read:?}");
            }
        }
        // Both fields say the same, whichever of them is there.
        assert_eq!(read(&[11], &[]), read(&[11], &["id_str"]));
        assert_eq!(read(&[11], &[]), read(&[11], &["media_key"]));
    }

    #[test]
    fn a_gif_is_a_silent_video() {
        let Extraction::Media(info) = parse(GIF, None).expect("extraction") else {
            panic!("expected media");
        };
        assert_eq!(info.id, "1700000000000000003-1700000000000000301");
        // The post is nothing but the GIF, so the title names who posted it.
        assert_eq!(info.title, "Sample Creator on X");
        assert_eq!(info.description, None);
        assert_eq!(info.duration_ms, None);
        let [only] = info.formats.as_slice() else {
            panic!("expected one format, got {:?}", info.formats);
        };
        assert_eq!(only.id, "http");
        assert_eq!(only.kind, FormatKind::VideoOnly);
        assert_eq!(only.note.as_deref(), Some("no sound"));
        assert_eq!(only.protocol, Protocol::Http);
        assert_eq!(only.ext, "mp4");
        assert_eq!(only.tbr_kbps, None);
        // Its link carries no frame size; the attachment's own is used.
        assert_eq!((only.width, only.height), (Some(350), Some(262)));
        assert!(only.url.path().starts_with("/tweet_video/"));
    }

    #[test]
    fn one_picture_is_a_file() {
        let Extraction::File(file) = parse(PICTURE, None).expect("extraction") else {
            panic!("expected a file");
        };
        assert_eq!(file.extractor, "x");
        assert_eq!(file.name, "Pc0401iiiiJJJJ.jpg");
        // The picture as it was uploaded, not the smaller one shown in the post.
        assert_eq!(
            file.url.as_str(),
            "https://pbs.twimg.com/media/Pc0401iiiiJJJJ.jpg?name=orig"
        );
        assert_eq!(
            file.webpage_url.as_str(),
            "https://x.com/sample_creator/status/1700000000000000004"
        );
        assert_eq!(file.size, None);
        assert!(file.http_headers.is_empty());
        assert_eq!(
            parse(PICTURE, Some(1)).expect("picked"),
            Extraction::File(file)
        );

        // The size asked for can be changed without a rebuild.
        let mut patches = PatchSet::new();
        patches.set(ID, "picture_size", "4096x4096".into());
        let reply = serde_json::from_str(PICTURE).expect("json");
        let Extraction::File(file) = from_json(&reply, None, &patches).expect("patched") else {
            panic!("expected a file");
        };
        assert_eq!(file.url.query(), Some("name=4096x4096"));
    }

    #[test]
    fn several_pictures() {
        let Extraction::Playlist(list) = parse(PICTURES, None).expect("extraction") else {
            panic!("expected a playlist");
        };
        assert_eq!(list.id, "1700000000000000005");
        assert_eq!(list.title.as_deref(), Some("Two from today"));
        let links: Vec<&str> = list
            .entries
            .iter()
            .map(|entry| match entry {
                PlaylistEntry::Url { url, .. } => url.as_str(),
                other => panic!("expected a link, got {other:?}"),
            })
            .collect();
        assert_eq!(
            links,
            [
                "https://pbs.twimg.com/media/Pc0501iiiiJJJJ.jpg?name=orig",
                "https://pbs.twimg.com/media/Pc0502iiiiJJJJ.jpg?name=orig"
            ]
        );
        // The links are plain files on another host: nothing of ours claims them.
        for link in links {
            assert_eq!(classify(&url(link)), None);
        }

        // A link with /photo/2 is that one picture.
        let Extraction::File(second) = parse(PICTURES, Some(2)).expect("picked") else {
            panic!("expected a file");
        };
        assert_eq!(second.name, "Pc0502iiiiJJJJ.jpg");
        assert_eq!(
            second.webpage_url.as_str(),
            "https://x.com/sample_creator/status/1700000000000000005/photo/2"
        );
    }

    #[test]
    fn pictures_and_videos_together() {
        let Extraction::Playlist(list) = parse(MIXED, None).expect("extraction") else {
            panic!("expected a playlist");
        };
        let [
            PlaylistEntry::Url { url: picture, .. },
            PlaylistEntry::Media(video),
        ] = list.entries.as_slice()
        else {
            panic!("expected a picture and a video, got {:?}", list.entries);
        };
        assert_eq!(
            picture.as_str(),
            "https://pbs.twimg.com/media/Pc0601iiiiJJJJ.jpg?name=orig"
        );
        // The video is the post's second attachment, and is numbered so.
        assert_eq!(video.id, "1700000000000000006-1700000000000000602");
        assert_eq!(video.title, "A still and the clip (2)");
        assert_eq!(
            video.webpage_url.as_str(),
            "https://x.com/sample_creator/status/1700000000000000006/video/2"
        );
        assert_eq!(
            video.formats.last().map(|f| f.id.as_str()),
            Some("http-2176")
        );

        assert!(matches!(parse(MIXED, Some(1)), Ok(Extraction::File(_))));
        let Extraction::Media(picked) = parse(MIXED, Some(2)).expect("picked") else {
            panic!("expected media");
        };
        assert_eq!(picked, *video);
    }

    #[test]
    fn posts_that_cannot_be_read() {
        // Signed out, a post kept for signed-in readers is a bare tombstone.
        assert!(matches!(
            parse(SIGN_IN, None),
            Err(ExtractError::LoginRequired)
        ));
        // A tombstone with words says why.
        assert!(matches!(
            parse(TOMBSTONE, None),
            Err(ExtractError::NotFound)
        ));
        assert!(matches!(
            parse(SUSPENDED, None),
            Err(ExtractError::NotFound)
        ));
        // Deleted, or never there: a reply without a result.
        assert!(matches!(parse(GONE, None), Err(ExtractError::NotFound)));

        let tombstone = |words: &str| {
            let reply = json!({"data": {"tweetResult": {"result": {
                "__typename": "TweetTombstone",
                "tombstone": {"text": {"text": words}}
            }}}});
            from_json(&reply, None, &PatchSet::new()).expect_err("tombstone")
        };
        assert!(matches!(
            tombstone(
                "Age-restricted adult content. This content might not be appropriate for \
                 people under 18 years old. To view this media, you\u{2019}ll need to log in to X. \
                 Learn more"
            ),
            ExtractError::LoginRequired
        ));
        assert!(matches!(
            tombstone("This Post was deleted by the Post author. Learn more"),
            ExtractError::NotFound
        ));
        assert!(matches!(
            tombstone("This Post has been withheld in your country. Learn more"),
            ExtractError::GeoBlocked
        ));
        // Words we have no kind for are passed on as the site wrote them.
        match tombstone("This Post violated the X Rules. Learn more") {
            ExtractError::Refused(why) => assert_eq!(why, "This Post violated the X Rules"),
            other => panic!("expected a refusal, got {other}"),
        }

        let unavailable = |reason: Value| {
            let reply = json!({"data": {"tweetResult": {"result": {
                "__typename": "TweetUnavailable", "reason": reason
            }}}});
            from_json(&reply, None, &PatchSet::new()).expect_err("unavailable")
        };
        assert!(matches!(
            unavailable(json!("NsfwLoggedOut")),
            ExtractError::LoginRequired
        ));
        assert!(matches!(
            unavailable(json!("Protected")),
            ExtractError::NotFound
        ));
        assert!(matches!(unavailable(json!(null)), ExtractError::NotFound));
        assert!(matches!(
            unavailable(json!("NsfwViewerHasNoStatedAge")),
            ExtractError::LoginRequired
        ));
        // "age" inside another word is not an age check.
        assert!(matches!(
            unavailable(json!("Damaged")),
            ExtractError::Refused(_)
        ));
        match unavailable(json!("SomethingNew")) {
            ExtractError::Refused(why) => assert_eq!(why, "the post is unavailable (SomethingNew)"),
            other => panic!("expected a refusal, got {other}"),
        }
    }

    #[test]
    fn replies_that_are_not_a_post() {
        let read = |reply: Value| from_json(&reply, None, &PatchSet::new()).expect_err("no post");
        assert!(matches!(
            read(json!({"errors": [{"message": "Rate limit exceeded", "code": 88}]})),
            ExtractError::RateLimited
        ));
        assert!(matches!(
            read(json!({"errors": [{"message": "Not authorized to view this post."}], "data": {}})),
            ExtractError::LoginRequired
        ));
        match read(json!({"errors": [{"message": "Dependency: Unspecified."}], "data": {}})) {
            ExtractError::Refused(why) => assert_eq!(why, "Dependency: Unspecified"),
            other => panic!("expected a refusal, got {other}"),
        }
        // Shapes we do not know are a parse failure, never a guess.
        for odd in [
            json!({}),
            json!({"data": null}),
            json!({"data": {"tweetResult": {"result": {"__typename": "SomethingNew"}}}}),
            json!({"data": {"tweetResult": {"result": {"__typename": "Tweet"}}}}),
        ] {
            let err = read(odd.clone());
            assert!(matches!(err, ExtractError::Parse { .. }), "{odd}: {err}");
            assert!(err.to_string().contains("may need an update"), "{err}");
        }
        // Errors beside a post that did arrive are ignored.
        let mut both: Value = serde_json::from_str(VIDEO).expect("json");
        both["errors"] = json!([{"message": "Dependency: Unspecified"}]);
        assert!(from_json(&both, None, &PatchSet::new()).is_ok());
    }

    #[test]
    fn a_repost_is_read_as_the_original() {
        // The sample also comes wrapped with a note on what readers may do.
        let Extraction::Media(info) = parse(REPOST, None).expect("extraction") else {
            panic!("expected media");
        };
        assert_eq!(info.id, "1690000000000000011-1690000000000001101");
        assert_eq!(info.title, "Whoopsie-daisy");
        assert_eq!(
            info.webpage_url.as_str(),
            "https://x.com/other_creator/status/1690000000000000011"
        );
        assert_eq!(
            info.uploader.as_ref().and_then(|u| u.id.as_deref()),
            Some("other_creator")
        );
        assert_eq!(info.formats.len(), 4);

        // If the original cannot be read, the repost itself still can.
        let mut reply: Value = serde_json::from_str(REPOST).expect("json");
        reply["data"]["tweetResult"]["result"]["tweet"]["legacy"]["retweeted_status_result"] =
            json!({"result": {"__typename": "TweetTombstone"}});
        let Extraction::Media(info) = from_json(&reply, None, &PatchSet::new()).expect("repost")
        else {
            panic!("expected media");
        };
        assert_eq!(info.id, "1700000000000000011-1690000000000001101");
        assert_eq!(info.title, "RT @other_creator: Whoopsie-daisy");
    }

    #[test]
    fn media_of_a_quoted_post() {
        // The post has only words; the video belongs to the post it quotes,
        // and is handed back as that post's.
        let Extraction::Media(info) = parse(QUOTED, None).expect("extraction") else {
            panic!("expected media");
        };
        assert_eq!(info.id, "1690000000000000007-1690000000000000701");
        assert_eq!(info.title, "Some test animation");
        assert_eq!(
            info.webpage_url.as_str(),
            "https://x.com/other_creator/status/1690000000000000007"
        );
        assert_eq!(
            info.uploader.as_ref().map(|u| u.name.as_str()),
            Some("Other Creator")
        );
        assert_eq!(info.duration_ms, Some(35_219));
        assert_eq!(info.timestamp, Some(1_595_002_200));
        let ids: Vec<&str> = info.formats.iter().map(|f| f.id.as_str()).collect();
        assert_eq!(ids, ["hls", "http-256", "http-832", "http-2176"]);

        // A post with media of its own keeps it, whatever it quotes.
        let mut reply: Value = serde_json::from_str(VIDEO).expect("json");
        reply["data"]["tweetResult"]["result"]["quoted_status_result"] =
            post_in(QUOTED)["quoted_status_result"].clone();
        let Extraction::Media(own) = from_json(&reply, None, &PatchSet::new()).expect("own") else {
            panic!("expected media");
        };
        assert_eq!(own.id, "1700000000000000001-1700000000000000101");

        // Words only, quoting a post that is gone: nothing to download.
        let mut reply: Value = serde_json::from_str(QUOTED).expect("json");
        reply["data"]["tweetResult"]["result"]["quoted_status_result"] =
            json!({"result": {"__typename": "TweetTombstone"}});
        match from_json(&reply, None, &PatchSet::new()) {
            Err(ExtractError::NoMedia(page)) => assert_eq!(
                page.as_str(),
                "https://x.com/sample_creator/status/1700000000000000007"
            ),
            other => panic!("expected no media, got {other:?}"),
        }
    }

    #[test]
    fn a_video_in_a_card() {
        let Extraction::Media(info) = parse(CARD_VIDEO, None).expect("extraction") else {
            panic!("expected media");
        };
        assert_eq!(info.id, "1700000000000000009-1700000000000000901");
        assert_eq!(info.title, "WATCH: the full media session 🎙");
        assert_eq!(info.duration_ms, Some(324_484));
        let ids: Vec<&str> = info.formats.iter().map(|f| f.id.as_str()).collect();
        assert_eq!(ids, ["hls", "http-288", "http-832", "http-2176"]);
        assert_eq!(
            (info.formats[3].width, info.formats[3].height),
            (Some(1280), Some(720))
        );
        assert_eq!(info.thumbnails.len(), 1);

        // A card whose description cannot be read holds nothing.
        let mut reply: Value = serde_json::from_str(CARD_VIDEO).expect("json");
        reply["data"]["tweetResult"]["result"]["card"]["legacy"]["binding_values"][0]["value"]["string_value"] =
            json!("{not json");
        assert!(matches!(
            from_json(&reply, None, &PatchSet::new()),
            Err(ExtractError::NoMedia(_))
        ));
    }

    #[test]
    fn a_card_that_plays_another_site() {
        match parse(CARD_PLAYER, None).expect("extraction") {
            Extraction::Redirect(to) => {
                assert_eq!(to.as_str(), "https://player.videos.example/video/551?h=abc")
            }
            other => panic!("expected a hand-off, got {other:?}"),
        }
        // The other site's link is not ours to match again.
        assert_eq!(
            classify(&url("https://player.videos.example/video/551?h=abc")),
            None
        );

        // A card of a kind we do nothing with: the post has no media.
        let mut reply: Value = serde_json::from_str(CARD_PLAYER).expect("json");
        reply["data"]["tweetResult"]["result"]["card"]["legacy"]["name"] = json!("summary");
        assert!(matches!(
            from_json(&reply, None, &PatchSet::new()),
            Err(ExtractError::NoMedia(_))
        ));
    }

    #[test]
    fn a_card_for_a_broadcast_or_a_space() {
        for kind in [None, Some("3691233323:audiospace"), Some("audiospace")] {
            let mut reply: Value = serde_json::from_str(CARD_BROADCAST).expect("json");
            if let Some(kind) = kind {
                reply["data"]["tweetResult"]["result"]["card"]["legacy"]["name"] = json!(kind);
            }
            let err = from_json(&reply, None, &PatchSet::new()).expect_err("live");
            assert!(
                matches!(err, ExtractError::NotSupported(_)),
                "{kind:?}: {err}"
            );
            assert_eq!(
                err.to_string(),
                "X broadcasts and Spaces aren't supported yet"
            );
        }
    }

    #[test]
    fn media_the_site_holds_back() {
        // The attachment is listed, without files and with a reason.
        let held = |availability: Value| {
            let mut reply: Value = serde_json::from_str(VIDEO).expect("json");
            let item = &mut reply["data"]["tweetResult"]["result"]["legacy"]["extended_entities"]["media"]
                [0];
            item["video_info"]["variants"] = json!([]);
            item["ext_media_availability"] = availability;
            from_json(&reply, None, &PatchSet::new()).expect_err("held back")
        };
        assert!(matches!(
            held(json!({"status": "Unavailable", "reason": "Geoblocked"})),
            ExtractError::GeoBlocked
        ));
        match held(json!({"status": "Unavailable", "reason": "Dmcaed"})) {
            ExtractError::Refused(why) => assert!(why.contains("copyright"), "{why}"),
            other => panic!("expected a refusal, got {other}"),
        }
        match held(json!({"status": "Unavailable"})) {
            ExtractError::Refused(why) => assert_eq!(why, "the media is unavailable (Unavailable)"),
            other => panic!("expected a refusal, got {other}"),
        }
        // No files and no reason: there is simply nothing there.
        assert!(matches!(
            held(json!({"status": "Available"})),
            ExtractError::NoMedia(_)
        ));
    }

    #[test]
    fn requests() {
        let none = PatchSet::new();
        assert_eq!(
            guest_url(&none).expect("guest").as_str(),
            "https://api.x.com/1.1/guest/activate.json"
        );
        let query = query_url(&none, "1700000000000000001").expect("query");
        assert_eq!(query.host_str(), Some("api.x.com"));
        assert_eq!(
            query.path(),
            "/graphql/2ICDjqPd81tulZcYrtpTuQ/TweetResultByRestId"
        );
        let sent: Vec<(String, Value)> = query
            .query_pairs()
            .map(|(name, value)| {
                (
                    name.into_owned(),
                    serde_json::from_str(&value).expect("json"),
                )
            })
            .collect();
        let names: Vec<&str> = sent.iter().map(|(name, _)| name.as_str()).collect();
        assert_eq!(names, ["variables", "features", "fieldToggles"]);
        assert_eq!(sent[0].1["tweetId"], "1700000000000000001");
        assert_eq!(
            sent[1].1.as_object().map(|switches| switches.len()),
            Some(19)
        );
        assert!(sent[2].1.is_object());

        // Everything the site may change can be replaced without a rebuild.
        let patches = PatchSet::from_json(
            r#"{"x": {
                "api_base": "http://127.0.0.1:9/",
                "guest_path": "/guest",
                "query_id": "NewId",
                "operation": "PostById",
                "variables": "{\"postId\":\"{id}\"}",
                "features": "{\"a\":true}",
                "field_toggles": "{}"
            }}"#,
        )
        .expect("patches");
        assert_eq!(
            guest_url(&patches).expect("guest").as_str(),
            "http://127.0.0.1:9/guest"
        );
        let query = query_url(&patches, "42").expect("query");
        assert_eq!(query.path(), "/graphql/NewId/PostById");
        let sent: Vec<(String, String)> = query.query_pairs().into_owned().collect();
        assert_eq!(sent[0], ("variables".into(), r#"{"postId":"42"}"#.into()));
        assert_eq!(sent[1], ("features".into(), r#"{"a":true}"#.into()));
        assert_eq!(sent[2], ("fieldToggles".into(), "{}".into()));

        let mut broken = PatchSet::new();
        broken.set(ID, "api_base", "not a link".into());
        assert!(matches!(
            guest_url(&broken),
            Err(ExtractError::Parse { .. })
        ));
        assert!(matches!(
            query_url(&broken, "42"),
            Err(ExtractError::Parse { .. })
        ));
    }
}
