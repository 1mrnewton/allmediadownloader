//! Reddit posts (reddit.com, redd.it, v.redd.it). See `docs/extractors/reddit.md`.

use allmedia_extract::{
    BoxFuture, ExtractCx, ExtractError, Extraction, Extractor, Url, host_matches,
};

const ID: &str = "reddit";

/// Reddit posts: hosted videos, GIFs, pictures, galleries and link posts.
#[derive(Debug, Clone, Copy, Default)]
pub struct Reddit;

/// What a Reddit link points at.
#[derive(Debug, PartialEq, Eq)]
enum Link {
    /// A post. `community` is the path it was given under (`r/pics`,
    /// `user/someone`), if the link says.
    Post {
        community: Option<String>,
        id: String,
    },
    /// A hosted video by its own id, which is not the post's id.
    Video(String),
    /// A share link: an HTTP redirect to the post.
    Share,
}

fn classify(url: &Url) -> Option<Link> {
    let is_id = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric());
    let is_name = |s: &str| {
        !s.is_empty()
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    };
    let post = |community: Option<String>, id: &str| {
        is_id(id).then(|| Link::Post {
            community,
            id: id.to_ascii_lowercase(),
        })
    };
    let parts: Vec<&str> = url.path_segments()?.filter(|s| !s.is_empty()).collect();

    if host_matches(url, "redd.it") {
        return match (url.host_str()?, parts.as_slice()) {
            ("redd.it" | "www.redd.it", [id]) => post(None, id),
            ("v.redd.it", [id]) if is_id(id) => Some(Link::Video((*id).to_owned())),
            // i.redd.it and preview.redd.it are plain files.
            _ => None,
        };
    }
    if !host_matches(url, "reddit.com") {
        return None;
    }
    match parts.as_slice() {
        ["r", name, "comments", id, ..] if is_name(name) => post(Some(format!("r/{name}")), id),
        ["user" | "u", name, "comments", id, ..] if is_name(name) => {
            post(Some(format!("user/{name}")), id)
        }
        ["comments", id, ..] | ["gallery", id] => post(None, id),
        ["video", id] if is_id(id) => Some(Link::Video((*id).to_owned())),
        ["r" | "user" | "u", name, "s", code] if is_name(name) && is_id(code) => Some(Link::Share),
        _ => None,
    }
}

impl Extractor for Reddit {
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
        Box::pin(async move { Err(ExtractError::Unsupported(url.clone())) })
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
        let post = |community: Option<&str>| {
            Some(Link::Post {
                community: community.map(str::to_owned),
                id: "1abc23".into(),
            })
        };
        let video = || Some(Link::Video("vid0example1".into()));
        for (link, want) in [
            (
                "https://www.reddit.com/r/aww/comments/1abc23/a_slug/",
                post(Some("r/aww")),
            ),
            (
                "https://old.reddit.com/r/aww/comments/1abc23",
                post(Some("r/aww")),
            ),
            (
                "https://new.reddit.com/r/aww/comments/1ABC23/a/kd9x/?context=3",
                post(Some("r/aww")),
            ),
            (
                "https://np.reddit.com/r/aww/comments/1abc23/",
                post(Some("r/aww")),
            ),
            (
                "https://reddit.com/user/some-one/comments/1abc23/a_slug",
                post(Some("user/some-one")),
            ),
            (
                "https://www.reddit.com/u/some_one/comments/1abc23",
                post(Some("user/some_one")),
            ),
            ("https://www.reddit.com/comments/1abc23", post(None)),
            ("https://www.reddit.com/gallery/1abc23", post(None)),
            ("https://redd.it/1abc23", post(None)),
            ("https://www.reddit.com/video/vid0example1", video()),
            ("https://v.redd.it/vid0example1", video()),
            ("https://v.redd.it/vid0example1/", video()),
            (
                "https://www.reddit.com/r/aww/s/AbCdEf1234",
                Some(Link::Share),
            ),
            // Listings.
            ("https://www.reddit.com/", None),
            ("https://www.reddit.com/r/aww", None),
            ("https://www.reddit.com/r/aww/top/?t=all", None),
            ("https://www.reddit.com/r/aww/comments/", None),
            ("https://www.reddit.com/user/some_one", None),
            ("https://www.reddit.com/user/some_one/submitted/", None),
            // Files, which need no extractor.
            ("https://i.redd.it/abc123.jpg", None),
            ("https://preview.redd.it/abc123.jpg?width=640", None),
            ("https://v.redd.it/vid0example1/DASH_720.mp4", None),
            // Other sites.
            ("https://reddit.com.example/r/aww/comments/1abc23", None),
            ("https://notredd.it/1abc23", None),
        ] {
            assert_eq!(classify(&url(link)), want, "{link}");
        }
    }
}
