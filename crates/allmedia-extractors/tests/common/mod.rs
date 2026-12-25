//! What the tests of the sites whose videos are streams share.

use allmedia_extract::{ExtractError, Selection, Selector, types::MediaInfo};
use allmedia_net::{NetConfig, RetryPolicy};

/// A network that reports a refusal at once.
pub(crate) fn no_retries() -> NetConfig {
    NetConfig {
        retry: RetryPolicy {
            max_attempts: 1,
            ..RetryPolicy::default()
        },
        ..NetConfig::default()
    }
}

pub(crate) fn ids(info: &MediaInfo) -> Vec<&str> {
    info.formats.iter().map(|f| f.id.as_str()).collect()
}

/// What the app downloads when nobody chose: the id of a format, or of a
/// picture and its sound.
pub(crate) fn default_choice(info: &MediaInfo) -> String {
    choice(info, "bv*+ba/b/ba")
}

pub(crate) fn choice(info: &MediaInfo, selector: &str) -> String {
    let selector = Selector::parse(selector).expect("selector");
    match selector.select(&info.formats, info.duration_ms) {
        Some(Selection::Single(f)) => f.id.clone(),
        Some(Selection::Merge { video, audio }) => format!("{}+{}", video.id, audio.id),
        None => "nothing".to_owned(),
    }
}

/// An answer for a manifest that gives no qualities, and the error it ends in
/// when there is nothing else to download.
pub(crate) struct Unreadable {
    pub(crate) name: &'static str,
    pub(crate) status: u16,
    pub(crate) body: &'static str,
    pub(crate) is_reported: fn(&ExtractError) -> bool,
}

pub(crate) const UNREADABLE: [Unreadable; 5] = [
    Unreadable {
        name: "refused",
        status: 403,
        body: "",
        is_reported: |e| e.http_status() == Some(403),
    },
    Unreadable {
        name: "no manifest",
        status: 200,
        body: "<html></html>",
        is_reported: |e| matches!(e, ExtractError::NoMedia(_)),
    },
    Unreadable {
        name: "broken",
        status: 200,
        body: "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=9\n",
        is_reported: |e| matches!(e, ExtractError::Parse { .. }),
    },
    Unreadable {
        name: "protected",
        status: 200,
        body: "#EXTM3U\n\
            #EXT-X-SESSION-KEY:METHOD=SAMPLE-AES,URI=\"skd://key\",\
            KEYFORMAT=\"com.apple.streamingkeydelivery\"\n\
            #EXT-X-STREAM-INF:BANDWIDTH=900000,RESOLUTION=720x1280\nv.m3u8\n",
        is_reported: |e| matches!(e, ExtractError::Drm),
    },
    Unreadable {
        name: "too many requests",
        status: 429,
        body: "",
        is_reported: |e| matches!(e, ExtractError::RateLimited),
    },
];
