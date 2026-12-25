//! Public Instagram posts and reels. See `docs/extractors/instagram.md`.

use allmedia_extract::{BoxFuture, ExtractCx, ExtractError, Extraction, Extractor, Url};

const ID: &str = "instagram";

/// Public Instagram posts and reels.
#[derive(Debug, Clone, Copy, Default)]
pub struct Instagram;

/// What an Instagram link points at.
#[derive(Debug, PartialEq, Eq)]
enum Link {
    /// A post, reel or video, by its shortcode.
    Post(String),
    /// A share link. The site redirects it to the post.
    Share,
    /// A story or a highlight. The site shows these to signed-in people only.
    Story,
}

/// The kinds of post page: `/p/<code>/`, `/reel/<code>/` and so on.
const POST_KINDS: &[&str] = &["p", "reel", "reels", "tv"];

/// First path segments that are never a user name.
const NOT_USERS: &[&str] = &["share", "stories", "explore", "accounts", "api", "s"];

fn classify(url: &Url) -> Option<Link> {
    if !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    let host = url.host_str()?.trim_end_matches('.').to_ascii_lowercase();
    let sub = host
        .strip_suffix("instagram.com")
        .or_else(|| host.strip_suffix("instagr.am"))?;
    // Other subdomains (help, about, business) are different sites.
    if !matches!(sub, "" | "www." | "m.") {
        return None;
    }
    classify_path(url)
}

/// [`classify`] without the look at the host. Also used on the address a
/// share link leads to.
fn classify_path(url: &Url) -> Option<Link> {
    let parts: Vec<&str> = url.path_segments()?.filter(|s| !s.is_empty()).collect();
    match parts.as_slice() {
        ["stories", _, ..] | ["s", _, ..] => Some(Link::Story),
        ["share", _] | ["share", _, _] => Some(Link::Share),
        [kind, code, ..] if POST_KINDS.contains(kind) => shortcode(kind, code),
        [user, kind, code, ..] if POST_KINDS.contains(kind) && is_user(user) => {
            shortcode(kind, code)
        }
        _ => None,
    }
}

fn shortcode(kind: &str, code: &str) -> Option<Link> {
    // `/reels/audio/<id>/` is the page of a sound, not a post.
    let sound_page = kind == "reels" && code == "audio";
    let valid = code
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'));
    (valid && !sound_page).then(|| Link::Post(code.to_owned()))
}

fn is_user(name: &str) -> bool {
    !NOT_USERS.contains(&name)
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_'))
}

impl Extractor for Instagram {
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
                Some(Link::Story) => Err(ExtractError::LoginRequired),
                Some(Link::Post(_) | Link::Share) => {
                    Err(ExtractError::NotSupported("Instagram posts"))
                }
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

    fn post(code: &str) -> Option<Link> {
        Some(Link::Post(code.to_owned()))
    }

    #[test]
    fn links() {
        for (link, want) in [
            (
                "https://www.instagram.com/p/CxAmPlE0001/",
                post("CxAmPlE0001"),
            ),
            ("https://instagram.com/p/CxAmPlE0001", post("CxAmPlE0001")),
            (
                "http://instagram.com/p/CxAmPlE0001/?utm_source=ig_web_copy_link&img_index=2",
                post("CxAmPlE0001"),
            ),
            (
                "https://www.instagram.com/reel/CxAmPlE0002/",
                post("CxAmPlE0002"),
            ),
            (
                "https://www.instagram.com/reels/CxAmPlE0002/",
                post("CxAmPlE0002"),
            ),
            (
                "https://www.instagram.com/tv/CxAmPlE0003/",
                post("CxAmPlE0003"),
            ),
            (
                "https://m.instagram.com/reel/Cx-_mPlE002",
                post("Cx-_mPlE002"),
            ),
            (
                "https://www.instagram.com/some.user_1/p/CxAmPlE0001/",
                post("CxAmPlE0001"),
            ),
            (
                "https://www.instagram.com/some.user_1/reel/CxAmPlE0002/",
                post("CxAmPlE0002"),
            ),
            (
                "https://www.instagram.com/p/CxAmPlE0001/embed/captioned/",
                post("CxAmPlE0001"),
            ),
            ("https://instagr.am/p/CxAmPlE0001/", post("CxAmPlE0001")),
            (
                "https://www.instagr.am/reel/CxAmPlE0002",
                post("CxAmPlE0002"),
            ),
            (
                "https://www.instagram.com/share/reel/BAexampleToken",
                Some(Link::Share),
            ),
            (
                "https://www.instagram.com/share/p/BAexampleToken/",
                Some(Link::Share),
            ),
            (
                "https://www.instagram.com/share/BAexampleToken",
                Some(Link::Share),
            ),
            // Profiles, tags, explore and the rest belong to nobody here.
            ("https://www.instagram.com/some.user_1/", None),
            ("https://www.instagram.com/some.user_1/reels/", None),
            ("https://www.instagram.com/explore/tags/sunset/", None),
            ("https://www.instagram.com/explore/", None),
            ("https://www.instagram.com/reels/", None),
            ("https://www.instagram.com/reels/audio/123456789/", None),
            ("https://www.instagram.com/share/", None),
            ("https://www.instagram.com/p/", None),
            ("https://www.instagram.com/p/bad%20code/", None),
            ("https://www.instagram.com/accounts/p/CxAmPlE0001/", None),
            ("https://www.instagram.com/", None),
            ("https://help.instagram.com/p/CxAmPlE0001/", None),
            ("https://instagram.com.example/p/CxAmPlE0001/", None),
            ("https://notinstagram.com/p/CxAmPlE0001/", None),
            ("ftp://instagram.com/p/CxAmPlE0001/", None),
        ] {
            assert_eq!(classify(&url(link)), want, "{link}");
        }
    }

    #[test]
    fn stories_and_highlights_are_recognised() {
        for link in [
            "https://www.instagram.com/stories/some.user_1/",
            "https://www.instagram.com/stories/some.user_1/3000000000000000001/",
            "https://www.instagram.com/stories/highlights/18000000000000001/",
            "https://www.instagram.com/s/aGlnaGxpZ2h0OjE4MDAwMDAwMDAwMDAwMDAx",
        ] {
            assert_eq!(classify(&url(link)), Some(Link::Story), "{link}");
        }
        assert_eq!(classify(&url("https://www.instagram.com/stories/")), None);
    }
}
