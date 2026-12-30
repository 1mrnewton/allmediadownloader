//! Twitch, which is not built yet. Its links are named for what they are.
//!
//! The page of a channel describes its last clips and recordings for search
//! engines, each with the link of a player that a script fills. To the generic
//! extractor that is a list of ten videos, and none of them opens. The answer
//! here needs no request. See `docs/extractors/twitch.md`.

use allmedia_extract::{
    BoxFuture, ExtractCx, ExtractError, Extraction, Extractor, Url, host_matches,
};

const ID: &str = "twitch";

const CHANNELS: ExtractError = ExtractError::NotSupported("Twitch channels");
const VIDEOS: ExtractError = ExtractError::NotSupported("Twitch videos");
const CLIPS: ExtractError = ExtractError::NotSupported("Twitch clips");
const COLLECTIONS: ExtractError = ExtractError::NotSupported("Twitch collections");
const CATEGORIES: ExtractError = ExtractError::NotSupported("Twitch categories");

/// Pages of the site itself, where other links have the name of a channel.
const SITE_PAGES: &[&str] = &[
    "bits",
    "broadcast",
    "downloads",
    "drops",
    "inventory",
    "jobs",
    "login",
    "prime",
    "search",
    "settings",
    "signup",
    "store",
    "subscriptions",
    "team",
    "turbo",
    "wallet",
];

/// What a link to the site is answered with. `None` for a page that is nothing
/// to watch.
fn answer(url: &Url) -> Option<ExtractError> {
    if !matches!(url.scheme(), "http" | "https") || !host_matches(url, "twitch.tv") {
        return None;
    }
    let host = url.host_str()?.trim_end_matches('.');
    let parts: Vec<&str> = url.path_segments()?.filter(|s| !s.is_empty()).collect();
    let asks_for = |name: &str| url.query_pairs().any(|(key, _)| key == name);
    match (host, parts.as_slice()) {
        ("player.twitch.tv", _) if asks_for("video") => Some(VIDEOS),
        ("player.twitch.tv", _) if asks_for("channel") => Some(CHANNELS),
        ("clips.twitch.tv", [_, ..]) => Some(CLIPS),
        ("twitch.tv" | "www.twitch.tv" | "m.twitch.tv", parts) => match parts {
            ["videos", _, ..] | [_, "v" | "video", _, ..] => Some(VIDEOS),
            ["clip", _, ..] | [_, "clip", _, ..] => Some(CLIPS),
            ["collections", _, ..] => Some(COLLECTIONS),
            ["directory", ..] => Some(CATEGORIES),
            [name] | [name, _] if is_channel(name) => Some(CHANNELS),
            _ => None,
        },
        _ => None,
    }
}

/// Whether this can be the name of a channel: up to 25 letters, digits and
/// underscores.
fn is_channel(name: &str) -> bool {
    (2..=25).contains(&name.len())
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        && !SITE_PAGES.contains(&name.to_ascii_lowercase().as_str())
}

/// Live streams, their recordings and clips on Twitch: named, and not yet
/// downloaded.
#[derive(Debug, Clone, Copy, Default)]
pub struct Twitch;

impl Extractor for Twitch {
    fn id(&self) -> &'static str {
        ID
    }

    fn matches(&self, url: &Url) -> bool {
        answer(url).is_some()
    }

    fn refuses(&self, _url: &Url) -> bool {
        true
    }

    fn extract<'a>(
        &'a self,
        _cx: &'a ExtractCx,
        url: &'a Url,
    ) -> BoxFuture<'a, Result<Extraction, ExtractError>> {
        Box::pin(async {
            Err(answer(url).unwrap_or_else(|| ExtractError::Unsupported(url.clone())))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_are_named_for_what_they_are() {
        let registry = crate::registry();
        for (link, want) in [
            ("https://www.twitch.tv/twitch", Some("Twitch channels")),
            ("https://twitch.tv/Some_Name/", Some("Twitch channels")),
            ("http://m.twitch.tv/twitch?x=1", Some("Twitch channels")),
            (
                "https://www.twitch.tv/twitch/videos?filter=all",
                Some("Twitch channels"),
            ),
            (
                "https://www.twitch.tv/twitch/clips",
                Some("Twitch channels"),
            ),
            (
                "https://player.twitch.tv/?channel=twitch&parent=a.example",
                Some("Twitch channels"),
            ),
            (
                "https://player.twitch.tv/?video=214380141&parent=meta.tag",
                Some("Twitch videos"),
            ),
            (
                "https://www.twitch.tv/videos/1234567",
                Some("Twitch videos"),
            ),
            (
                "https://www.twitch.tv/twitch/video/1234567",
                Some("Twitch videos"),
            ),
            (
                "https://www.twitch.tv/twitch/clip/SomeWords-AbC_1",
                Some("Twitch clips"),
            ),
            (
                "https://clips.twitch.tv/SomeWords?x=1",
                Some("Twitch clips"),
            ),
            (
                "https://www.twitch.tv/collections/aBcD1234",
                Some("Twitch collections"),
            ),
            (
                "https://www.twitch.tv/directory/category/chess",
                Some("Twitch categories"),
            ),
            ("https://www.twitch.tv/", None),
            ("https://www.twitch.tv/downloads", None),
            ("https://www.twitch.tv/p/en/about/", None),
            ("https://player.twitch.tv/", None),
            ("https://clips.twitch.tv/", None),
            ("https://help.twitch.tv/s/article", None),
            ("https://nottwitch.tv/twitch", None),
            ("ftp://www.twitch.tv/twitch", None),
        ] {
            let url = Url::parse(link).expect("url");
            let got = answer(&url).map(|error| match error {
                ExtractError::NotSupported(what) => what,
                other => panic!("{link}: {other:?}"),
            });
            assert_eq!(got, want, "{link}");
            let claimed = registry.find(&url).is_some_and(|found| found.id() == ID);
            assert_eq!(claimed, want.is_some(), "{link}");
        }
    }
}
