use std::{future::Future, pin::Pin};

use allmedia_types::{FileInfo, MediaInfo, Playlist};
use url::Url;

use crate::{Embed, ExtractCx, ExtractError};

/// A boxed, sendable future. Written out instead of pulling in `futures` or
/// `async-trait` just for this alias.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// What an extractor found at a link.
#[derive(Debug, Clone, PartialEq)]
pub enum Extraction {
    /// One item and all the formats it's offered in.
    Media(Box<MediaInfo>),
    /// An ordinary file (a shared cloud file, a release asset). Nothing to
    /// choose: callers download it as it is, under its own name.
    File(Box<FileInfo>),
    /// Several items (an album, a carousel, a folder).
    Playlist(Playlist),
    /// The link belongs to another site (an embedded player, a short link);
    /// the registry passes it to whichever extractor matches.
    Redirect(Url),
    /// The same for a page that has more videos than the one that a player on
    /// another page shows, and had to leave them out. The registry adds them to
    /// [`MediaInfo::left_out`] or [`Playlist::left_out`] of what it finds
    /// there.
    Embed(Box<Embed>),
}

/// One site, or one family of links.
///
/// Implementations should keep site constants that tend to change (API keys
/// the site's own web app uses, GraphQL query ids, client versions) in the
/// [`crate::PatchSet`], so they can be updated without a new build.
pub trait Extractor: Send + Sync {
    /// Short stable name, e.g. `"tiktok"`. Also the key into the patch set.
    fn id(&self) -> &'static str;

    /// Whether this extractor handles `url`. Must be cheap: no I/O.
    fn matches(&self, url: &Url) -> bool;

    /// Whether [`Extractor::extract`] is sure to find nothing at `url`, which
    /// this extractor handles: it only has a good reason to give, such as that
    /// profiles are not supported or that a service is protected. A UI offers
    /// no download of such a link by itself. As cheap as
    /// [`Extractor::matches`]: no I/O.
    fn refuses(&self, _url: &Url) -> bool {
        false
    }

    /// Finds the media at `url`.
    fn extract<'a>(
        &'a self,
        cx: &'a ExtractCx,
        url: &'a Url,
    ) -> BoxFuture<'a, Result<Extraction, ExtractError>>;
}

/// True if `url` is `http(s)` on `domain` or any of its subdomains.
/// `host_matches(url, "tiktok.com")` accepts `www.tiktok.com` and `vm.tiktok.com`.
pub fn host_matches(url: &Url, domain: &str) -> bool {
    if !matches!(url.scheme(), "http" | "https") {
        return false;
    }
    let Some(host) = url.host_str() else {
        return false;
    };
    let host = host.trim_end_matches('.');
    host.eq_ignore_ascii_case(domain)
        || (host.len() > domain.len()
            && host.as_bytes()[host.len() - domain.len() - 1] == b'.'
            && host[host.len() - domain.len()..].eq_ignore_ascii_case(domain))
}

#[cfg(test)]
mod tests {
    use super::host_matches;
    use url::Url;

    fn url(s: &str) -> Url {
        Url::parse(s).expect("valid url")
    }

    #[test]
    fn hosts() {
        assert!(host_matches(&url("https://tiktok.com/x"), "tiktok.com"));
        assert!(host_matches(&url("https://www.TikTok.com/x"), "tiktok.com"));
        assert!(host_matches(&url("https://vm.tiktok.com/x"), "tiktok.com"));
        assert!(!host_matches(&url("https://nottiktok.com/x"), "tiktok.com"));
        assert!(!host_matches(
            &url("https://tiktok.com.evil.io/x"),
            "tiktok.com"
        ));
        assert!(!host_matches(&url("ftp://tiktok.com/x"), "tiktok.com"));
    }
}
