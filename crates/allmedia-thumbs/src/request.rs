use std::fmt;

use allmedia_net::{Url, shown};

/// Which picture to get, and for whom.
#[derive(Clone, PartialEq, Eq)]
pub struct ThumbRequest {
    /// The link of the picture, `http` or `https`.
    pub url: Url,
    /// Headers the site wants with the link (`Referer`, `Cookie`...). They go
    /// to the link's own origin (scheme, host and port) and, when that
    /// redirects, to no other. Those that would change what the reply is
    /// (`Accept`, `Range`...) are left out.
    pub headers: Vec<(String, String)>,
    /// Whether the page the link was found on is itself in a private network
    /// or on this machine. Only then may the picture be there too.
    ///
    /// A page on the internet could otherwise make this machine ask the
    /// user's router for something. When in doubt, say `false`;
    /// [`is_local`](crate::is_local) tells it from the page's link.
    pub page_is_local: bool,
}

impl ThumbRequest {
    /// A picture of a public page, without headers.
    pub fn new(url: Url) -> Self {
        Self {
            url,
            headers: Vec::new(),
            page_is_local: false,
        }
    }
}

/// Without the values of the headers and the query of the link, which can be
/// secret.
impl fmt::Debug for ThumbRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self {
            url,
            headers,
            page_is_local,
        } = self;
        let names: Vec<&str> = headers.iter().map(|(name, _)| name.as_str()).collect();
        f.debug_struct("ThumbRequest")
            .field("url", &shown(url))
            .field("headers", &names)
            .field("page_is_local", page_is_local)
            .finish()
    }
}
