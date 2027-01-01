//! The caller's link and headers, and every request built from them.

use std::{fmt, time::Duration};

use allmedia_hls::ByteRange;
use allmedia_net::{
    HopHeaders, HostPermit, Net, NetError, NetResponse, RequestBuilder, SendOptions,
    header::{
        ACCEPT, ACCEPT_ENCODING, ACCEPT_LANGUAGE, HeaderName, HeaderValue, ORIGIN, RANGE, REFERER,
        USER_AGENT,
    },
    is_credential, shown,
};
use url::Url;

use crate::{StreamError, queue};

/// A playlist link and the headers its server needs (a referer, a user
/// agent, cookies).
///
/// The headers go with the playlist request and with every playlist, key and
/// piece on the origin of `url` (its scheme, host and port). A stream often
/// has its pieces on another one. Requests that are made for that one carry
/// only what a browser that plays the stream sends to every host: `Referer`,
/// `Origin`, `User-Agent`, `Accept` and `Accept-Language`. Many hosts serve
/// pieces to visitors of the right page only, and that is what a `Referer` is
/// given for, by an extractor as much as by a user or a browser extension
/// that hands over the playlist's link. So these five are the exception to
/// the rule that what comes with a link stays on its origin: they say what
/// is being watched and with what, and prove nothing about who the user is.
/// Everything else (`Cookie`, `Authorization`, a token under any
/// name) is for the origin of `url` alone.
///
/// A redirect to another origin leaves all of them behind, those too, and a
/// way back doesn't bring them again.
///
/// A `Range` or `Accept-Encoding` header is left out of piece requests,
/// which set their own.
///
/// What [`StreamRequest::each_hop`] gives is not bound to an origin: it is
/// asked at every link of the stream, and after every redirect.
///
/// `Debug` hides the values of the headers that [`is_credential`] recognises
/// and names the link as [`shown`] does.
#[derive(Clone, PartialEq, Eq)]
pub struct StreamRequest {
    /// The playlist.
    pub url: Url,
    /// Header names and values, sent as written.
    pub headers: Vec<(String, String)>,
    /// What the stream is, in the caller's words: see
    /// [`StreamRequest::identity`].
    pub identity: Option<String>,
    /// Asked for more headers at each link a request goes to, such as the
    /// cookies of its site. It is asked nothing by default.
    pub each_hop: HopHeaders,
}

impl fmt::Debug for StreamRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let headers = self.headers.iter().map(|(name, value)| {
            let hidden = is_credential(name);
            (name.as_str(), if hidden { "***" } else { value })
        });
        f.debug_struct("StreamRequest")
            .field("url", &shown(&self.url))
            .field("headers", &headers.collect::<Vec<_>>())
            .field("identity", &self.identity)
            .finish()
    }
}

impl StreamRequest {
    /// A request with no headers.
    pub fn new(url: Url) -> Self {
        Self {
            url,
            headers: Vec::new(),
            identity: None,
            each_hop: HopHeaders::default(),
        }
    }

    /// Adds a header.
    pub fn header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.headers.push((name.into(), value.into()));
        self
    }

    /// Sets [`StreamRequest::each_hop`].
    pub fn each_hop(mut self, headers: HopHeaders) -> Self {
        self.each_hop = headers;
        self
    }

    /// Says what the stream is: `job 42, format hls-720`. The text is for
    /// [`fetch`](crate::fetch) alone and is never sent.
    ///
    /// It decides which pieces in a folder a later fetch accepts. Without
    /// it, a piece is the same piece only if its whole link is the same, so
    /// links that were signed anew bring everything again. With it, a piece
    /// is known by this text, the file name at the end of its link and its
    /// byte range, and a fetch carries on when the rest of the link has
    /// changed.
    ///
    /// In return the caller promises that the same text always means the
    /// same stream: the same content at the same quality. A text used for
    /// two streams can mix their pieces. An empty text says nothing and
    /// counts as none.
    pub fn identity(mut self, text: impl Into<String>) -> Self {
        self.identity = Some(text.into());
        self
    }
}

/// One checked header of the caller's.
#[derive(Debug, Clone)]
struct Header {
    name: HeaderName,
    value: HeaderValue,
    /// Goes to the hosts a stream's pieces are on, wherever that is
    /// ([`FOR_EVERY_HOST`]).
    everywhere: bool,
    /// Left out of piece requests.
    own_on_pieces: bool,
}

/// What a browser says to every host it gets a part of a page from.
const FOR_EVERY_HOST: [HeaderName; 5] = [REFERER, ORIGIN, USER_AGENT, ACCEPT, ACCEPT_LANGUAGE];

/// Builds every request of one plan or fetch.
#[derive(Debug, Clone)]
pub(crate) struct Sender {
    net: Net,
    /// The link the caller gave: its origin is the one the headers belong to.
    home: Url,
    headers: Vec<Header>,
    /// Keeps the headers from going where a redirect leads.
    options: SendOptions,
}

impl Sender {
    /// Checks the link and the headers once, before anything is sent.
    pub(crate) fn new(net: &Net, request: &StreamRequest) -> Result<Self, StreamError> {
        if !is_http(&request.url) {
            return Err(StreamError::BadLink { piece: None });
        }
        let mut headers = Vec::with_capacity(request.headers.len());
        for (name, value) in &request.headers {
            let bad = || StreamError::BadHeader(name.clone());
            let name = HeaderName::from_bytes(name.trim().as_bytes()).map_err(|_| bad())?;
            let value = HeaderValue::from_str(value).map_err(|_| bad())?;
            headers.push(Header {
                everywhere: FOR_EVERY_HOST.contains(&name),
                own_on_pieces: name == RANGE || name == ACCEPT_ENCODING,
                name,
                value,
            });
        }
        Ok(Self {
            net: net.clone(),
            home: request.url.clone(),
            options: SendOptions::new()
                .for_origin(headers.iter().map(|h| &h.name))
                .each_hop(&request.each_hop),
            headers,
        })
    }

    /// Waits until the host of `url` has room for a request.
    /// [`HostPermit::offer`] hands that on to [`send`](Self::send), so that
    /// what has changed meanwhile can be looked at in between.
    pub(crate) async fn slot(&self, url: &Url) -> Result<HostPermit, NetError> {
        self.net.limiter().acquire(url).await
    }

    /// Sends a request that was built here.
    pub(crate) async fn send(&self, request: RequestBuilder) -> Result<NetResponse, NetError> {
        self.net.send_with(request.build()?, &self.options).await
    }

    /// See [`queue::long_wait`].
    pub(crate) fn long_wait(&self, error: &NetError) -> Option<Duration> {
        queue::long_wait(&self.net, error)
    }

    /// The end for a request that is not repeated: see
    /// [`StreamError::rate_limited`].
    pub(crate) fn rate_limited(&self, error: NetError) -> Result<StreamError, NetError> {
        StreamError::rate_limited(&self.net, error)
    }

    /// The request for a playlist.
    pub(crate) fn playlist(&self, url: &Url) -> RequestBuilder {
        let mut builder = self.net.get(url.clone());
        let home = self.home.origin() == url.origin();
        for header in &self.headers {
            if !header.everywhere && !home {
                continue;
            }
            builder = builder.header(&header.name, &header.value);
        }
        builder
    }

    /// The request for a piece: the whole file, or `range` of it.
    ///
    /// Compression is turned off, because the bytes are counted against the
    /// byte range and the length the server declares.
    pub(crate) fn piece(&self, url: &Url, range: Option<ByteRange>) -> RequestBuilder {
        let mut builder = self
            .net
            .get(url.clone())
            .header(ACCEPT_ENCODING, "identity");
        let home = self.home.origin() == url.origin();
        for header in &self.headers {
            if header.own_on_pieces || (!header.everywhere && !home) {
                continue;
            }
            builder = builder.header(&header.name, &header.value);
        }
        if let Some(range) = range {
            let last = range.end().saturating_sub(1);
            builder = builder.header(RANGE, format!("bytes={}-{last}", range.offset));
        }
        builder
    }
}

/// True for the two kinds of link this crate asks for.
pub(crate) fn is_http(url: &Url) -> bool {
    matches!(url.scheme(), "http" | "https")
}

#[cfg(test)]
mod tests {
    use allmedia_net::NetConfig;

    use super::*;

    fn url(text: &str) -> Url {
        Url::parse(text).expect("a url")
    }

    fn sender(request: &StreamRequest) -> Sender {
        let net = Net::new(&NetConfig::default()).expect("a client");
        Sender::new(&net, request).expect("a valid request")
    }

    /// The headers of a built request, lower-case names, in order.
    fn sent(builder: RequestBuilder) -> Vec<(String, String)> {
        let request = builder.build().expect("a request");
        request
            .headers()
            .iter()
            .map(|(name, value)| {
                (
                    name.as_str().to_owned(),
                    value.to_str().expect("text").to_owned(),
                )
            })
            .collect()
    }

    fn has(headers: &[(String, String)], name: &str) -> bool {
        headers.iter().any(|(sent, _)| sent == name)
    }

    #[test]
    fn what_is_no_browsers_goes_only_to_the_origin_it_was_given_for() {
        let request = StreamRequest::new(url("https://media.example/show/index.m3u8"))
            .header("Cookie", "session=1")
            .header("Authorization", "Bearer abc")
            .header("X-Mine", "1")
            .header("Referer", "https://media.example/watch");
        let sender = sender(&request);

        let home = sent(sender.piece(&url("https://media.example/show/seg-1.ts"), None));
        for name in ["cookie", "authorization", "x-mine", "referer"] {
            assert!(has(&home, name), "{name}");
        }

        for other in [
            "https://cdn.example/show/seg-1.ts",
            "http://media.example/show/seg-1.ts",
            "https://media.example:8443/show/seg-1.ts",
        ] {
            let away = sent(sender.piece(&url(other), None));
            assert!(!has(&away, "cookie"), "{other}");
            assert!(!has(&away, "authorization"), "{other}");
            assert!(!has(&away, "x-mine"), "{other}");
            assert!(has(&away, "referer"), "{other}");

            let playlist = sent(sender.playlist(&url(other)));
            assert!(!has(&playlist, "cookie"), "{other}");
            assert!(!has(&playlist, "x-mine"), "{other}");
            assert!(has(&playlist, "referer"), "{other}");
        }
    }

    #[test]
    fn debug_hides_what_identifies_the_user() {
        let request = StreamRequest::new(url("https://me:pw1@media.example/i.m3u8?sig=pw2"))
            .header("Cookie", "pw3")
            .header("X-Token", "pw4")
            .header("Referer", "https://media.example/watch");
        let printed = format!("{request:?}");
        assert!(!printed.contains("pw"), "{printed}");
        assert!(printed.contains("https://media.example/watch"), "{printed}");
    }

    #[test]
    fn a_piece_asks_for_its_range_and_for_no_compression() {
        let request = StreamRequest::new(url("https://media.example/index.m3u8"))
            .header("Range", "bytes=0-1")
            .header("Accept-Encoding", "gzip");
        let sender = sender(&request);
        let range = ByteRange {
            length: 500,
            offset: 1000,
        };
        let headers = sent(sender.piece(&url("https://media.example/all.ts"), Some(range)));
        assert_eq!(
            headers,
            [
                ("accept-encoding".to_owned(), "identity".to_owned()),
                ("range".to_owned(), "bytes=1000-1499".to_owned()),
            ]
        );

        let whole = sent(sender.piece(&url("https://media.example/seg.ts"), None));
        assert!(!has(&whole, "range"));
    }

    #[test]
    fn a_header_that_cannot_be_sent_is_refused_by_name() {
        let net = Net::new(&NetConfig::default()).expect("a client");
        for (name, value) in [("Bad Name", "x"), ("X-Token", "line\nbreak")] {
            let request =
                StreamRequest::new(url("https://media.example/index.m3u8")).header(name, value);
            match Sender::new(&net, &request) {
                Err(StreamError::BadHeader(named)) => assert_eq!(named, name),
                other => panic!("expected a header error, got {other:?}"),
            }
        }
    }

    #[test]
    fn only_http_links_are_taken() {
        let net = Net::new(&NetConfig::default()).expect("a client");
        for link in ["file:///etc/hosts", "ftp://media.example/index.m3u8"] {
            let request = StreamRequest::new(url(link));
            assert!(matches!(
                Sender::new(&net, &request),
                Err(StreamError::BadLink { piece: None })
            ));
        }
    }
}
