//! Bluesky posts (bsky.app). See `docs/extractors/bluesky.md`.

use allmedia_extract::{BoxFuture, ExtractCx, ExtractError, Extraction, Extractor, Url};

const ID: &str = "bluesky";

/// Bluesky posts (bsky.app): videos, pictures and links to other sites.
#[derive(Debug, Clone, Copy, Default)]
pub struct Bluesky;

/// A post, as a link names it.
#[derive(Debug, PartialEq, Eq)]
struct PostRef {
    /// The author's handle or DID.
    actor: String,
    /// The post's key within the author's posts.
    rkey: String,
}

fn classify(url: &Url) -> Option<PostRef> {
    let host = url.host_str()?;
    if !matches!(url.scheme(), "http" | "https") || !matches!(host, "bsky.app" | "www.bsky.app") {
        return None;
    }
    let parts: Vec<&str> = url.path_segments()?.filter(|s| !s.is_empty()).collect();
    let ["profile", actor, "post", rkey] = parts.as_slice() else {
        return None;
    };
    // Some apps escape the colons of a DID when they share a link.
    let actor = actor.replace("%3A", ":").replace("%3a", ":");
    let is_did = actor.starts_with("did:plc:") || actor.starts_with("did:web:");
    let is_handle = actor.contains('.') && !actor.contains(':');
    let word = |s: &str, extra: &str| {
        !s.is_empty()
            && s.chars()
                .all(|c| c.is_ascii_alphanumeric() || extra.contains(c))
    };
    ((is_did || is_handle) && word(&actor, ".-:") && word(rkey, "._~:-")).then(|| PostRef {
        actor,
        rkey: (*rkey).to_owned(),
    })
}

impl Extractor for Bluesky {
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
        for (link, want) in [
            (
                "https://bsky.app/profile/sample.example/post/3kabcdefghi2x",
                Some(("sample.example", "3kabcdefghi2x")),
            ),
            (
                "https://www.bsky.app/profile/sample.example/post/3kabcdefghi2x/?ref=x",
                Some(("sample.example", "3kabcdefghi2x")),
            ),
            (
                "https://bsky.app/profile/did:plc:aaaabbbbccccddddeeeeffff/post/3k",
                Some(("did:plc:aaaabbbbccccddddeeeeffff", "3k")),
            ),
            (
                "https://bsky.app/profile/did%3Aweb%3Asample.example/post/3k",
                Some(("did:web:sample.example", "3k")),
            ),
            ("https://bsky.app/profile/sample.example", None),
            ("https://bsky.app/profile/sample.example/feed/news", None),
            ("https://bsky.app/profile/sample.example/lists/3k", None),
            ("https://bsky.app/profile/sample.example/post/", None),
            (
                "https://bsky.app/profile/sample.example/post/3k/liked-by",
                None,
            ),
            ("https://bsky.app/profile/nodots/post/3k", None),
            ("https://bsky.app/profile/a.example/post/3k%2F..", None),
            ("https://bsky.app.example/profile/a.example/post/3k", None),
            ("https://notbsky.app/profile/a.example/post/3k", None),
            ("ftp://bsky.app/profile/a.example/post/3k", None),
        ] {
            let want = want.map(|(actor, rkey)| PostRef {
                actor: actor.into(),
                rkey: rkey.into(),
            });
            assert_eq!(classify(&url(link)), want, "{link}");
        }
    }
}
