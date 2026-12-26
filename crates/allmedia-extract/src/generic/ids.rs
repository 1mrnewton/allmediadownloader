//! What a video of a page is known by when the page is read again.
//!
//! The place on the page will not do: when a video is added in front of the
//! others, each of them would have the id of its neighbour. The link to its
//! file tells them apart, without the parts that are new each time, such as a
//! signature. An id that does change finds nothing, which is no harm: the
//! wrong video would be.

use std::collections::HashMap;

use url::{Position, Url};

use super::media_ext;

/// Parameters that say which file is meant, whatever the path is. Written
/// like [`plain`] has them.
const FILE_NAMES: &[&str] = &[
    "id",
    "vid",
    "video",
    "videoid",
    "clip",
    "clipid",
    "media",
    "mediaid",
    "asset",
    "assetid",
    "episode",
    "episodeid",
    "track",
    "trackid",
    "item",
    "itemid",
    "file",
    "fileid",
    "filename",
    "name",
    "path",
    "src",
    "source",
    "url",
];

/// Parameters that let a visitor in for some time, or that keep an old copy
/// from being shown. Written like [`plain`] has them.
const PASSES: &[&str] = &[
    "accesstoken",
    "auth",
    "authkey",
    "cachebuster",
    "cb",
    "exp",
    "expire",
    "expires",
    "expiry",
    "hdnea",
    "hdntl",
    "hdnts",
    "hmac",
    "jwt",
    "keypairid",
    "nocache",
    "nonce",
    "policy",
    "rand",
    "random",
    "rnd",
    "session",
    "sessionid",
    "sid",
    "sig",
    "sign",
    "signature",
    "timestamp",
    "token",
    "ts",
    "verify",
];
/// Passes if their value is a time, as in `e=1766700000`. In `s=2&e=5` it is
/// an episode.
const TIMES: &[&str] = &["e", "st", "t", "time"];
/// How those of cloud storage start.
const STORAGE_PASSES: &[&str] = &["xamz", "xgoog"];

/// An id for each video, by the link to its file. No two are the same, as
/// long as no two videos have the same link.
pub(super) fn of_files(files: &[Option<&Url>]) -> Vec<String> {
    let short: Vec<_> = files.iter().map(|url| url.map(lasting)).collect();
    let mut uses: HashMap<&str, usize> = HashMap::new();
    for id in short.iter().flatten() {
        *uses.entry(id).or_default() += 1;
    }
    let is_own = |id: &str| uses.get(id) == Some(&1);
    files
        .iter()
        .zip(&short)
        .map(|(url, id)| match (url, id) {
            (_, Some(id)) if is_own(id) => id.clone(),
            // Whole, but for the scheme: sites mix up `http` and `https`.
            (Some(url), _) => url[Position::BeforeUsername..].to_owned(),
            _ => String::new(),
        })
        .collect()
}

/// The parts of a link that stay the same: its path, and the parameters that
/// say what is behind it. Not the host, as many sites have several for their
/// files and name another one each time.
fn lasting(url: &Url) -> String {
    let names_a_file = media_ext(url).is_some();
    let mut kept: Vec<(String, String)> = url
        .query_pairs()
        .filter_map(|(name, value)| {
            let plain = plain(&name);
            if FILE_NAMES.contains(&plain.as_str()) {
                // Perhaps a link itself, with a signature of its own.
                let value = value.split('?').next().unwrap_or_default();
                return Some((name.into_owned(), value.to_owned()));
            }
            // A path to a script (`/get.php`) names no file: whatever may be
            // the name of one has to stay.
            let is_pass = plain.is_empty()
                || PASSES.contains(&plain.as_str())
                || STORAGE_PASSES.iter().any(|start| plain.starts_with(start))
                || (TIMES.contains(&plain.as_str()) && is_time(&value));
            (!names_a_file && !is_pass).then(|| (name.into_owned(), value.into_owned()))
        })
        .collect();
    kept.sort();
    let mut id = url.path().to_owned();
    for (i, (name, value)) in kept.iter().enumerate() {
        id.push(if i == 0 { '?' } else { '&' });
        id.push_str(name);
        if !value.is_empty() {
            id.push('=');
            id.push_str(value);
        }
    }
    id
}

/// The name of a parameter in one of its spellings: `video_id`, `videoId`.
fn plain(name: &str) -> String {
    let letters = name.chars().filter(|c| c.is_alphanumeric());
    letters.flat_map(char::to_lowercase).collect()
}

/// Whether a number can be a time of these years, in seconds or less.
fn is_time(value: &str) -> bool {
    value.len() >= 10 && value.bytes().all(|b| b.is_ascii_digit())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn url(link: &str) -> Url {
        let page = Url::parse("https://site.example/watch/42").expect("url");
        page.join(link).expect("link")
    }

    #[test]
    fn what_lasts_of_a_link() {
        for (link, id) in [
            ("https://cdn1.example/v/one.mp4", "/v/one.mp4"),
            // A pass, the count of an old copy, or the place on the page.
            ("/v/one.mp4?token=abc&expires=1766700000", "/v/one.mp4"),
            ("/v/one.mp4?hx=8f3a&st=99", "/v/one.mp4"),
            ("/a.mp3?_=3", "/a.mp3"),
            ("/a.mp4?v=20261224", "/a.mp4"),
            // A path that is the same for all of them.
            ("/hls/master.m3u8?id=7&token=x", "/hls/master.m3u8?id=7"),
            ("/video.mp4?t=1&VideoID=ab_c", "/video.mp4?VideoID=ab_c"),
            ("/get.php?token=x&clip=7", "/get.php?clip=7"),
            ("/get.php?n=7&X-Amz-Signature=x", "/get.php?n=7"),
            ("/get.php?n=7&_=12&e=1766700000", "/get.php?n=7"),
            ("/get.php?s=2&e=5", "/get.php?e=5&s=2"),
            ("/get?b=2&a=1", "/get?a=1&b=2"),
            ("/play?7f3a", "/play?7f3a"),
            ("/play", "/play"),
            // A link in a link.
            (
                "/proxy?url=https%3A%2F%2Fcdn.example%2Fa.mp4%3Ftoken%3Dx&sig=y",
                "/proxy?url=https://cdn.example/a.mp4",
            ),
        ] {
            assert_eq!(lasting(&url(link)), id, "{link}");
        }
    }

    #[test]
    fn no_two_files_have_one_id() {
        let links = [
            "/a.mp4",
            "/a.mp4?h=1",
            "/a.mp4?h=2",
            "https://cdn1.example/a.mp4?h=2",
            "https://me@cdn1.example/a.mp4?h=2",
            "/b.mp4?h=1",
            "/get?x=1%26y=2",
            "/get?x=1&y=2",
            "/get?x=1&y=3",
        ]
        .map(url);
        let mut files: Vec<_> = links.iter().map(Some).collect();
        files.insert(3, None);
        let ids = of_files(&files);
        assert_eq!(ids[0], "site.example/a.mp4");
        assert_eq!(ids[3], "", "it has no file");
        assert_eq!(ids[6], "/b.mp4");
        assert_eq!(ids[9], "/get?x=1&y=3");
        let different: std::collections::HashSet<_> = ids.iter().collect();
        assert_eq!(different.len(), ids.len(), "{ids:?}");
        assert!(of_files(&[]).is_empty());
    }
}
