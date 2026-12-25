//! Posts on X (x.com, twitter.com). See `docs/extractors/x.md`.

use allmedia_extract::{
    BoxFuture, ExtractCx, ExtractError, Extraction, Extractor, Url, host_matches,
};
use serde_json::Value;

const ID: &str = "x";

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
    use serde_json::json;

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
}
