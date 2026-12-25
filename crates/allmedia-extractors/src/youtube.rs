//! Videos on YouTube (youtube.com, youtu.be). See `docs/extractors/youtube.md`.

use allmedia_extract::{BoxFuture, ExtractCx, ExtractError, Extraction, Extractor, Url};

const ID: &str = "youtube";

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
        _cx: &'a ExtractCx,
        url: &'a Url,
    ) -> BoxFuture<'a, Result<Extraction, ExtractError>> {
        Box::pin(async move {
            match classify(url) {
                Some(Link::Video(_)) => Err(ExtractError::NotSupported("YouTube videos")),
                Some(Link::List) => Err(LISTS),
                None => Err(ExtractError::Unsupported(url.clone())),
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn url(s: &str) -> Url {
        Url::parse(s).expect("url")
    }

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
}
