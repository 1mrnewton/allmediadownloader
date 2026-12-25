//! Bluesky posts (bsky.app). See `docs/extractors/bluesky.md`.

use allmedia_extract::{
    BoxFuture, ExtractCx, ExtractError, Extraction, Extractor, PatchSet, Url, util::link,
};
use serde_json::Value;

const ID: &str = "bluesky";

/// Defaults for values kept in the [`PatchSet`].
const API_BASE: &str = "https://public.api.bsky.app";
const SIGNED_IN_LABEL: &str = "!no-unauthenticated";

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
        cx: &'a ExtractCx,
        url: &'a Url,
    ) -> BoxFuture<'a, Result<Extraction, ExtractError>> {
        Box::pin(async move {
            let post = classify(url).ok_or_else(|| ExtractError::Unsupported(url.clone()))?;
            let request = thread_url(&post, cx.patches())?;
            let thread: Value = cx.get_json(ID, &request, &[]).await.map_err(explain)?;
            from_thread(&thread, url, cx.patches())
        })
    }
}

fn thread_url(post: &PostRef, patches: &PatchSet) -> Result<Url, ExtractError> {
    let base = patches.str(ID, "api_base", API_BASE).trim_end_matches('/');
    let mut url = Url::parse(&format!("{base}/xrpc/app.bsky.feed.getPostThread"))
        .map_err(|e| ExtractError::parse(ID, format!("api_base: {e}")))?;
    url.query_pairs_mut()
        .append_pair(
            "uri",
            &format!("at://{}/app.bsky.feed.post/{}", post.actor, post.rkey),
        )
        .append_pair("depth", "0")
        .append_pair("parentHeight", "0");
    Ok(url)
}

/// The API answers 400 for a post or author that doesn't exist. The body says
/// so too, but a 400 can't mean anything else for the links we accept.
fn explain(e: ExtractError) -> ExtractError {
    match e.http_status() {
        Some(400 | 404) => ExtractError::NotFound,
        Some(429) => ExtractError::RateLimited,
        _ => e,
    }
}

/// Reads the media from a post-thread reply. No I/O.
fn from_thread(
    thread: &Value,
    asked: &Url,
    patches: &PatchSet,
) -> Result<Extraction, ExtractError> {
    let node = &thread["thread"];
    if let Some("app.bsky.feed.defs#notFoundPost" | "app.bsky.feed.defs#blockedPost") =
        node["$type"].as_str()
    {
        return Err(ExtractError::NotFound);
    }
    let post = &node["post"];
    if !post["record"].is_object() {
        return Err(ExtractError::parse(ID, "no post in the thread"));
    }
    // The author asked apps not to show their posts to signed-out people.
    let label = patches.str(ID, "signed_in_label", SIGNED_IN_LABEL);
    if post["author"]["labels"]
        .as_array()
        .is_some_and(|l| l.iter().any(|l| l["val"] == label))
    {
        return Err(ExtractError::LoginRequired);
    }
    if let Some(to) = link(&post["embed"]["external"]["uri"]) {
        return Ok(Extraction::Redirect(to));
    }
    Err(ExtractError::NoMedia(asked.clone()))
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

    const LINK: &str = include_str!("../tests/fixtures/bluesky-link.json");
    const SIGNED_IN: &str = include_str!("../tests/fixtures/bluesky-signed-in-only.json");

    fn json(s: &str) -> Value {
        serde_json::from_str(s).expect("json")
    }

    fn parse(thread: &Value) -> Result<Extraction, ExtractError> {
        let asked = url("https://bsky.app/profile/sample.example/post/3k");
        from_thread(thread, &asked, &PatchSet::new())
    }

    #[test]
    fn a_link_to_another_site_is_handed_over() {
        assert!(matches!(
            parse(&json(LINK)),
            Ok(Extraction::Redirect(to)) if to.as_str() == "https://video.example/watch/42"
        ));
    }

    #[test]
    fn failures() {
        assert!(matches!(
            parse(&json(SIGNED_IN)),
            Err(ExtractError::LoginRequired)
        ));

        for kind in ["notFoundPost", "blockedPost"] {
            let thread = serde_json::json!({
                "thread": { "$type": format!("app.bsky.feed.defs#{kind}") }
            });
            assert!(matches!(parse(&thread), Err(ExtractError::NotFound)));
        }

        let mut words_only = json(LINK);
        words_only["thread"]["post"]["embed"] = Value::Null;
        assert!(matches!(parse(&words_only), Err(ExtractError::NoMedia(_))));

        let err = parse(&json("{}")).expect_err("unknown shape");
        assert!(err.to_string().contains("may need an update"), "{err}");
    }
}
