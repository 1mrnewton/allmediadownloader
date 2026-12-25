//! Videos on YouTube (youtube.com, youtu.be). See `docs/extractors/youtube.md`.

use allmedia_extract::{
    BoxFuture, ExtractCx, ExtractError, Extraction, Extractor, PatchSet, Url, util::text,
};
use serde_json::Value;

const ID: &str = "youtube";

/// Defaults for values kept in the [`PatchSet`].
const WATCH_URL: &str = "https://www.youtube.com/watch";
/// Refusals are told apart by their English words.
const LANGUAGE: &str = "en";
/// The name the page's script assigns the player data to.
const PLAYER_MARKER: &str = "ytInitialPlayerResponse";

/// Lists of videos are a later step.
const LISTS: ExtractError = ExtractError::NotSupported("YouTube playlists and channels");

/// Videos on YouTube (youtube.com, youtu.be).
#[derive(Debug, Clone, Copy, Default)]
pub struct YouTube;

/// What a YouTube link points at.
#[derive(Debug, PartialEq, Eq)]
enum Link {
    /// The video with this id.
    Video(String),
    /// A playlist, a channel, a search or a feed.
    List,
}

fn classify(url: &Url) -> Option<Link> {
    if !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    let host = url.host_str()?.trim_end_matches('.').to_ascii_lowercase();
    let parts: Vec<&str> = url.path_segments()?.filter(|s| !s.is_empty()).collect();
    if matches!(host.as_str(), "youtu.be" | "www.youtu.be") {
        return match parts.as_slice() {
            [id] => video(id),
            _ => None,
        };
    }
    if !is_site(&host) {
        return None;
    }
    let param = |name: &str| {
        url.query_pairs()
            .find(|(key, value)| key == name && !value.is_empty())
            .map(|(_, value)| value.into_owned())
    };
    match parts.as_slice() {
        // A video that is part of a list is still the one video.
        ["watch"] => match param("v") {
            Some(id) => video(&id),
            None => param("list").map(|_| Link::List),
        },
        ["embed", "videoseries" | "live_stream"] => Some(Link::List),
        ["shorts" | "embed" | "live" | "v" | "e", id] => video(id),
        ["playlist" | "results"] => Some(Link::List),
        [
            "channel" | "c" | "user" | "feed" | "hashtag" | "browse",
            _,
            ..,
        ] => Some(Link::List),
        [handle, ..] if handle.len() > 1 && handle.starts_with('@') => Some(Link::List),
        _ => None,
    }
}

/// `youtube.com` and the host its embedded players use, with any subdomain
/// (`www.`, `m.`, `music.`).
fn is_site(host: &str) -> bool {
    ["youtube.com", "youtube-nocookie.com"].iter().any(|site| {
        host.strip_suffix(site)
            .is_some_and(|rest| rest.is_empty() || rest.ends_with('.'))
    })
}

/// Ids are 11 letters, digits, `_` or `-`.
fn video(id: &str) -> Option<Link> {
    let valid = id.len() == 11
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'));
    valid.then(|| Link::Video(id.to_owned()))
}

impl Extractor for YouTube {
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
            let id = match classify(url) {
                Some(Link::Video(id)) => id,
                Some(Link::List) => return Err(LISTS),
                None => return Err(ExtractError::Unsupported(url.clone())),
            };
            let patches = cx.patches();
            let request = watch_request(&id, patches)?;
            let (landed, page) = cx
                .get_text(&request, &request_headers(patches))
                .await
                .map_err(explain)?;
            let marker = patches.str(ID, "player_marker", PLAYER_MARKER);
            let reply = player_data(&page, marker).ok_or_else(|| {
                let host = landed.host_str().unwrap_or_default();
                ExtractError::parse(ID, format!("no player data in the page from {host}"))
            })?;
            from_reply(&reply)
        })
    }
}

/// The watch page of a video. Whatever form the link had, this is asked.
fn watch_request(id: &str, patches: &PatchSet) -> Result<Url, ExtractError> {
    let mut url = Url::parse(patches.str(ID, "watch_url", WATCH_URL))
        .map_err(|e| ExtractError::parse(ID, format!("watch_url: {e}")))?;
    url.query_pairs_mut().append_pair("v", id);
    Ok(url)
}

fn request_headers(patches: &PatchSet) -> Vec<(&'static str, &str)> {
    let mut headers = vec![("Accept-Language", patches.str(ID, "language", LANGUAGE))];
    // Empty: the client's own user agent, and no cookie.
    for (header, name) in [("User-Agent", "user_agent"), ("Cookie", "cookie")] {
        let value = patches.str(ID, name, "");
        if !value.is_empty() {
            headers.push((header, value));
        }
    }
    headers
}

fn explain(e: ExtractError) -> ExtractError {
    match e.http_status() {
        Some(429) => ExtractError::RateLimited,
        _ => e,
    }
}

/// The player data in a watch page: the object a script assigns to `marker`.
/// The name is used elsewhere in the page too, so only a place where `=` and
/// an object follow counts.
fn player_data(page: &str, marker: &str) -> Option<Value> {
    if marker.is_empty() {
        return None;
    }
    page.match_indices(marker).find_map(|(at, _)| {
        let rest = page[at + marker.len()..].trim_start();
        let object = rest.strip_prefix('=')?.trim_start();
        if !object.starts_with('{') {
            return None;
        }
        // The script goes on after the object; only the object is read.
        let mut values = serde_json::Deserializer::from_str(object).into_iter::<Value>();
        values.next()?.ok()
    })
}

/// Reads a player reply. No I/O.
fn from_reply(reply: &Value) -> Result<Extraction, ExtractError> {
    refusal(&reply["playabilityStatus"])?;
    Err(ExtractError::NotSupported("YouTube videos"))
}

/// Whether the site lets the video play, and if not, why not.
fn refusal(status: &Value) -> Result<(), ExtractError> {
    let Some(state) = status["status"].as_str() else {
        return Err(ExtractError::parse(ID, "no playability status"));
    };
    let reason = text(&status["reason"]).unwrap_or_default();
    let screen = &status["errorScreen"];
    let detail =
        text(
            &screen["playerInterstitialRenderer"]["content"]["interstitialViewModel"]["description"]
                ["content"],
        )
        .or_else(|| text(&screen["playerErrorMessageRenderer"]["subreason"]["simpleText"]))
        .unwrap_or_default();
    let said = |words: &str| {
        [&reason, &detail]
            .iter()
            .any(|s| s.to_lowercase().contains(words))
    };

    let age_check = !status["desktopLegacyAgeGateReason"].is_null()
        || matches!(state, "AGE_CHECK_REQUIRED" | "AGE_VERIFICATION_REQUIRED")
        || said("confirm your age");
    if age_check {
        return Err(ExtractError::LoginRequired);
    }
    if state == "OK" {
        return Ok(());
    }
    if state == "LOGIN_REQUIRED" {
        return Err(if said("private video") {
            ExtractError::NotFound
        } else {
            ExtractError::LoginRequired
        });
    }
    // Not "in your country" alone: a removal notice ends on those words too.
    if said("available in your country") {
        return Err(ExtractError::GeoBlocked);
    }
    // The longer text is the one that says why.
    let why = if detail.is_empty() { &reason } else { &detail };
    let why = why.trim_end_matches('.');
    let gone = matches!(
        why.to_lowercase().as_str(),
        "this video is unavailable" | "video unavailable"
    ) || said("removed by the uploader");
    Err(if state == "ERROR" && gone {
        ExtractError::NotFound
    } else if why.is_empty() {
        ExtractError::Refused(format!("YouTube answered {state}"))
    } else {
        ExtractError::Refused(why.to_owned())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn url(s: &str) -> Url {
        Url::parse(s).expect("url")
    }

    fn reply(fixture: &str) -> Value {
        serde_json::from_str(fixture).expect("fixture")
    }

    const PAGE: &str = include_str!("../tests/fixtures/youtube/watch-page.html");
    const AGE: &str = include_str!("../tests/fixtures/youtube/age.json");
    const COUNTRY: &str = include_str!("../tests/fixtures/youtube/country.json");
    const GONE: &str = include_str!("../tests/fixtures/youtube/gone.json");
    const LIVE_ENDED: &str = include_str!("../tests/fixtures/youtube/live-ended.json");
    const PRIVATE: &str = include_str!("../tests/fixtures/youtube/private.json");
    const REMOVED: &str = include_str!("../tests/fixtures/youtube/removed.json");
    const SIGN_IN_CHECK: &str = include_str!("../tests/fixtures/youtube/sign-in-check.json");
    const VIDEO: &str = include_str!("../tests/fixtures/youtube/video.json");

    #[test]
    fn links() {
        let video = Some(Link::Video("jNQXAC9IVRw".into()));
        for link in [
            "https://www.youtube.com/watch?v=jNQXAC9IVRw",
            "https://youtube.com/watch?v=jNQXAC9IVRw",
            "http://m.youtube.com/watch?v=jNQXAC9IVRw&t=5s",
            "https://music.youtube.com/watch?v=jNQXAC9IVRw&si=abc",
            "https://WWW.YouTube.com/watch?feature=share&v=jNQXAC9IVRw",
            // Part of a list, but one video.
            "https://www.youtube.com/watch?v=jNQXAC9IVRw&list=PL0123456789&index=2",
            "https://youtu.be/jNQXAC9IVRw",
            "https://youtu.be/jNQXAC9IVRw?t=3",
            "https://www.youtube.com/shorts/jNQXAC9IVRw",
            "https://www.youtube.com/shorts/jNQXAC9IVRw?feature=share",
            "https://www.youtube.com/embed/jNQXAC9IVRw",
            "https://www.youtube.com/live/jNQXAC9IVRw?si=abc",
            "https://www.youtube.com/v/jNQXAC9IVRw",
            "https://www.youtube-nocookie.com/embed/jNQXAC9IVRw",
            "https://youtube-nocookie.com/embed/jNQXAC9IVRw?rel=0",
        ] {
            assert_eq!(classify(&url(link)), video, "{link}");
        }
        for link in [
            "https://www.youtube.com/playlist?list=PL0123456789",
            "https://www.youtube.com/watch?list=PL0123456789",
            "https://www.youtube.com/embed/videoseries?list=PL0123456789",
            "https://www.youtube.com/embed/live_stream?channel=UC0123456789",
            "https://www.youtube.com/channel/UC4QobU6STFB0P71PMvOGN5A",
            "https://www.youtube.com/channel/UC4QobU6STFB0P71PMvOGN5A/videos",
            "https://www.youtube.com/c/jawed",
            "https://www.youtube.com/user/jawed/videos",
            "https://www.youtube.com/@jawed",
            "https://www.youtube.com/@jawed/live",
            "https://m.youtube.com/@jawed/shorts",
            "https://www.youtube.com/results?search_query=zoo",
            "https://www.youtube.com/feed/trending",
            "https://www.youtube.com/hashtag/zoo",
            "https://music.youtube.com/playlist?list=PL0123456789",
            "https://music.youtube.com/browse/MPREb_0123456789",
        ] {
            assert_eq!(classify(&url(link)), Some(Link::List), "{link}");
        }
        for link in [
            "https://www.youtube.com/",
            "https://www.youtube.com/about",
            "https://www.youtube.com/premium",
            "https://www.youtube.com/t/terms",
            "https://www.youtube.com/watch",
            "https://www.youtube.com/watch?v=",
            // Not an id: too short, too long, a character ids don't have.
            "https://www.youtube.com/watch?v=jNQXAC9IVR",
            "https://youtu.be/jNQXAC9IVRwx",
            "https://youtu.be/jNQXAC9IVR!",
            "https://youtu.be/",
            "https://www.youtube.com/shorts/",
            "https://www.youtube.com/feed",
            "https://www.youtube.com/@",
            "https://www.youtube.com/clip/UgkxjNQXAC9IVRw",
            "https://notyoutube.com/watch?v=jNQXAC9IVRw",
            "https://youtube.com.example.org/watch?v=jNQXAC9IVRw",
            "https://example.org/watch?v=jNQXAC9IVRw",
            "ftp://youtu.be/jNQXAC9IVRw",
        ] {
            assert_eq!(classify(&url(link)), None, "{link}");
        }
    }

    #[test]
    fn the_page_request() {
        let mut patches = PatchSet::new();
        let request = watch_request("jNQXAC9IVRw", &patches).expect("request");
        assert_eq!(
            request.as_str(),
            "https://www.youtube.com/watch?v=jNQXAC9IVRw"
        );
        assert_eq!(request_headers(&patches), [("Accept-Language", "en")]);

        patches.set(ID, "watch_url", "http://127.0.0.1:9/w".into());
        patches.set(ID, "language", "en-GB".into());
        patches.set(ID, "user_agent", "Test/1".into());
        patches.set(ID, "cookie", "a=b".into());
        let request = watch_request("jNQXAC9IVRw", &patches).expect("request");
        assert_eq!(request.as_str(), "http://127.0.0.1:9/w?v=jNQXAC9IVRw");
        assert_eq!(
            request_headers(&patches),
            [
                ("Accept-Language", "en-GB"),
                ("User-Agent", "Test/1"),
                ("Cookie", "a=b")
            ]
        );

        patches.set(ID, "watch_url", "not a link".into());
        assert!(matches!(
            watch_request("jNQXAC9IVRw", &patches),
            Err(ExtractError::Parse { .. })
        ));
    }

    #[test]
    fn player_data_in_a_page() {
        let data = player_data(PAGE, PLAYER_MARKER).expect("player data");
        assert_eq!(data, reply(VIDEO));
        assert_eq!(player_data(PAGE, "ytOtherName"), None);
        assert_eq!(player_data(PAGE, ""), None);

        // Other uses of the name come first; the script goes on after.
        let page = r#"<script>window['data'] = window.data || {}; if (data == {}) {}
            data  =
            {"a": {"b": "};</script>"}}; var next = {"c": 1};</script>"#;
        let found = player_data(page, "data").expect("object");
        assert_eq!(found["a"]["b"], "};</script>");
        // Cut off, as a page over the size limit would be.
        assert_eq!(player_data(r#"var data = {"a": {"b": 1"#, "data"), None);
        assert_eq!(player_data("var data = [1];", "data"), None);
    }

    #[test]
    fn refusals() {
        let refused = |fixture: &str| {
            let reply = reply(fixture);
            refusal(&reply["playabilityStatus"]).expect_err("refusal")
        };
        assert!(matches!(refused(AGE), ExtractError::LoginRequired));
        assert!(matches!(
            refused(SIGN_IN_CHECK),
            ExtractError::LoginRequired
        ));
        assert!(matches!(refused(PRIVATE), ExtractError::NotFound));
        assert!(matches!(refused(GONE), ExtractError::NotFound));
        assert!(matches!(refused(COUNTRY), ExtractError::GeoBlocked));
        // Its reason ends on "in your country", and is not about the country.
        assert!(matches!(
            refused(REMOVED),
            ExtractError::Refused(why) if why.starts_with("This video has been removed for")
                && !why.ends_with('.')
        ));
        assert!(matches!(
            refused(LIVE_ENDED),
            ExtractError::Refused(why) if why == "This live stream recording is not available"
        ));

        let reply = reply(VIDEO);
        assert!(refusal(&reply["playabilityStatus"]).is_ok());
    }

    #[test]
    fn refusals_in_other_shapes() {
        let refused = |status: Value| refusal(&status).expect_err("refusal");
        assert!(matches!(
            refused(json!({})),
            ExtractError::Parse { extractor: ID, .. }
        ));
        for state in ["AGE_CHECK_REQUIRED", "AGE_VERIFICATION_REQUIRED"] {
            assert!(matches!(
                refused(json!({ "status": state })),
                ExtractError::LoginRequired
            ));
        }
        assert!(matches!(
            refused(json!({ "status": "LOGIN_REQUIRED", "reason": "Please sign in" })),
            ExtractError::LoginRequired
        ));
        // The older place for the longer reason.
        let screen = json!({ "playerErrorMessageRenderer": { "subreason": { "simpleText":
            "The uploader has not made this video available in your country" } } });
        assert!(matches!(
            refused(
                json!({ "status": "UNPLAYABLE", "reason": "Video unavailable",
                "errorScreen": screen })
            ),
            ExtractError::GeoBlocked
        ));
        assert!(matches!(
            refused(json!({ "status": "ERROR",
                "reason": "This video has been removed by the uploader" })),
            ExtractError::NotFound
        ));
        // "Unavailable" for a stated reason is not "gone".
        assert!(matches!(
            refused(json!({ "status": "UNPLAYABLE", "reason": "Video unavailable" })),
            ExtractError::Refused(why) if why == "Video unavailable"
        ));
        assert!(matches!(
            refused(json!({ "status": "LIVE_STREAM_OFFLINE",
                "reason": "This live event will begin in 2 hours." })),
            ExtractError::Refused(why) if why == "This live event will begin in 2 hours"
        ));
        assert!(matches!(
            refused(json!({ "status": "UNPLAYABLE" })),
            ExtractError::Refused(why) if why == "YouTube answered UNPLAYABLE"
        ));
    }
}
