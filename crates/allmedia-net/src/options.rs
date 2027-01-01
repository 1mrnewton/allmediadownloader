use reqwest::header::{HeaderName, REFERER};

use crate::{HopCookies, HopHeaders, LimitNotes};

/// What a request asks of [`Net`](crate::Net) beyond its method, link, headers
/// and body. The default asks for nothing.
///
/// ```
/// use allmedia_net::SendOptions;
///
/// let options = SendOptions::new()
///     .for_origin(["X-Token", "User-Agent"])
///     .https_only();
/// ```
#[derive(Debug, Clone, Default)]
pub struct SendOptions {
    for_origin: Vec<HeaderName>,
    pub(crate) https_only: bool,
    pub(crate) kind: Kind,
    pub(crate) each_hop: HopHeaders,
    pub(crate) once: bool,
    pub(crate) no_reconnect: bool,
    pub(crate) cookies: Option<HopCookies>,
    pub(crate) limits: Option<LimitNotes>,
}

/// What the reply is, which decides about the connection it comes over.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum Kind {
    /// A page or an API's answer: unpacked on arrival.
    #[default]
    Page,
    /// The bytes of a file, as the server sends them.
    File,
    /// The same, over a connection that no other request shares.
    FilePart,
}

impl SendOptions {
    pub fn new() -> Self {
        Self::default()
    }

    /// Names headers of the request that are meant for the origin (scheme,
    /// host and port) of its link and for no other. The first redirect that
    /// leads to another origin leaves them behind, and they don't come back
    /// if a later one returns. Adds to the names given before.
    ///
    /// Only the caller knows which headers these are. What
    /// [`is_credential`] recognises, a login in the link and `Referer` need
    /// not be named: they never go to another origin.
    ///
    /// A text that can't be the name of a header is ignored.
    pub fn for_origin(mut self, names: impl IntoIterator<Item = impl AsRef<str>>) -> Self {
        let names = names.into_iter();
        self.for_origin
            .extend(names.filter_map(|name| name.as_ref().trim().parse::<HeaderName>().ok()));
        self
    }

    /// `headers` is asked for more headers at each link the request goes to,
    /// the first one and each one that a redirect leads to. What it gives for
    /// one of them is never sent to another, not even on the same server:
    /// unlike [`SendOptions::for_origin`], which is about the headers that the
    /// request has from the start.
    pub fn each_hop(mut self, headers: &HopHeaders) -> Self {
        self.each_hop = headers.clone();
        self
    }

    /// Keeps the cookies that are set on the way in `cookies`, and sends those
    /// that are there already, each only to the origin that has set it.
    ///
    /// Without this they last for the one request: a redirect that sets one
    /// gets it back at the next link and nobody sees it afterwards. This is
    /// for work of several requests, of which a later one goes straight to
    /// the link where the first one ended.
    pub fn keep_cookies(mut self, cookies: &HopCookies) -> Self {
        self.cookies = Some(cookies.clone());
        self
    }

    /// The request is not repeated, whatever the [`RetryPolicy`] says: the
    /// first failure is returned. For something that is not worth the waits.
    /// Redirects are followed as always.
    ///
    /// [`RetryPolicy`]: crate::RetryPolicy
    pub fn once(mut self) -> Self {
        self.once = true;
        self
    }

    /// A request that gets no answer, because the connection to the server or
    /// the proxy failed, is not repeated: that failure is returned at once.
    /// For who can do something better meanwhile than wait here. A status that
    /// is worth another try is repeated as always.
    pub fn no_reconnect(mut self) -> Self {
        self.no_reconnect = true;
        self
    }

    /// Notes in `notes` when a server turns the request away for now, and how
    /// long it is until it is asked again. For who shows a download that waits.
    pub fn note_limits(mut self, notes: &LimitNotes) -> Self {
        self.limits = Some(notes.clone());
        self
    }

    /// Allows `https` only, for the link itself and for every step of a
    /// redirect. A request that would go to another scheme is not sent:
    /// [`NetError::NotHttps`](crate::NetError::NotHttps).
    pub fn https_only(mut self) -> Self {
        self.https_only = true;
        self
    }

    /// The reply is a file, and its bytes are handed over as the server sends
    /// them. If they are packed (`Content-Encoding`), they stay packed, so
    /// that they agree with `Content-Length` and `Content-Range`, which count
    /// packed bytes. Without this a reply packed with gzip is unpacked.
    ///
    /// Nothing is said to the server. To have it send a file as it is, set
    /// `Accept-Encoding: identity`; some pack it all the same.
    pub fn file(mut self) -> Self {
        self.kind = Kind::File;
        self
    }

    /// Like [`SendOptions::file`], for one of several parts of a file that
    /// are fetched at the same time: the request gets a connection that it
    /// shares with no other.
    ///
    /// Over HTTP/2 all requests to a server share one TCP connection, so
    /// parts fetched side by side gain nothing where a server or the way to
    /// it limits the speed of each connection. This asks for HTTP/1.1. A
    /// server that has only HTTP/2, or takes no further connection, is asked
    /// again with HTTP/2.
    pub fn file_part(mut self) -> Self {
        self.kind = Kind::FilePart;
        self
    }

    /// Whether `name` stays behind when the request leaves its origin.
    pub(crate) fn stays(&self, name: &HeaderName) -> bool {
        name == REFERER || is_credential(name.as_str()) || self.for_origin.contains(name)
    }
}

/// Whether a header of this name proves to a site who the user is, whatever
/// its case: a cookie, a login, a token. Its value is no text to show or log.
///
/// The one list of such headers. It is about what is known of a name; a
/// header with any other can hold a secret too.
///
/// ```
/// use allmedia_net::is_credential;
///
/// assert!(is_credential("Cookie") && is_credential("X-Auth-Token"));
/// assert!(!is_credential("Referer") && !is_credential("User-Agent"));
/// ```
pub fn is_credential(name: &str) -> bool {
    let name = name.trim().to_ascii_lowercase();
    // As parts of a name, because sites make up their own: `X-Auth-Token`,
    // `X-CSRFToken`, `Proxy-Authorization`, `WWW-Authenticate`.
    [
        "cookie",
        "token",
        "secret",
        "password",
        "session",
        "api-key",
        "apikey",
        "x-auth",
        "authoriz",
        "authentic",
    ]
    .iter()
    .any(|part| name.contains(part))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn credentials_are_recognised_whatever_their_case() {
        for name in [
            "Cookie",
            "cookie2",
            "AUTHORIZATION",
            " proxy-authorization ",
            "WWW-Authenticate",
            "X-Token",
            "x-guest-token",
            "X-CSRFToken",
            "X-Api-Key",
        ] {
            assert!(is_credential(name), "{name}");
        }
        for name in ["Referer", "User-Agent", "Accept", "Range", "X-Client", ""] {
            assert!(!is_credential(name), "{name}");
        }
    }

    #[test]
    fn what_stays_is_what_was_named_and_what_is_known() {
        let options = SendOptions::new()
            .for_origin(["X-Client", "not a name", " User-Agent "])
            .for_origin(["x-other"]);
        for name in ["x-client", "user-agent", "x-other", "cookie", "referer"] {
            assert!(options.stays(&HeaderName::from_static(name)), "{name}");
        }
        for name in ["range", "accept", "x-third"] {
            assert!(!options.stays(&HeaderName::from_static(name)), "{name}");
        }
    }
}
