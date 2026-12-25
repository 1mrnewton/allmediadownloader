//! The caller's link and headers, and every request built from them.

use allmedia_hls::ByteRange;
use allmedia_net::{
    Net, RequestBuilder,
    header::{ACCEPT_ENCODING, HeaderName, HeaderValue, RANGE},
};
use url::Url;

use crate::StreamError;

/// A playlist link and the headers its server needs (a referer, a user
/// agent, cookies).
///
/// The headers go with the playlist request and with every piece. The ones
/// that carry credentials (`Cookie`, `Authorization`, `Proxy-Authorization`)
/// were given for the host of `url` and go only there: not to another host
/// the playlist redirects to, and not to pieces that live on another host.
/// A `Range` or `Accept-Encoding` header is left out of piece requests,
/// which set their own.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamRequest {
    /// The playlist.
    pub url: Url,
    /// Header names and values, sent as written.
    pub headers: Vec<(String, String)>,
    /// What the stream is, in the caller's words: see
    /// [`StreamRequest::identity`].
    pub identity: Option<String>,
}

impl StreamRequest {
    /// A request with no headers.
    pub fn new(url: Url) -> Self {
        Self {
            url,
            headers: Vec::new(),
            identity: None,
        }
    }

    /// Adds a header.
    pub fn header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.headers.push((name.into(), value.into()));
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
    /// Goes only to the host the caller named.
    credential: bool,
    /// Left out of piece requests.
    own_on_pieces: bool,
}

/// Builds every request of one plan or fetch.
#[derive(Debug, Clone)]
pub(crate) struct Sender {
    net: Net,
    /// The link the caller gave: the host its credentials belong to.
    home: Url,
    headers: Vec<Header>,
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
                credential: is_credential(&name),
                own_on_pieces: name == RANGE || name == ACCEPT_ENCODING,
                name,
                value,
            });
        }
        Ok(Self {
            net: net.clone(),
            home: request.url.clone(),
            headers,
        })
    }

    pub(crate) fn net(&self) -> &Net {
        &self.net
    }

    /// The request for a playlist.
    pub(crate) fn playlist(&self, url: &Url) -> RequestBuilder {
        let mut builder = self.net.get(url.clone());
        let home = same_host(&self.home, url);
        for header in &self.headers {
            if header.credential && !home {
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
        let home = same_host(&self.home, url);
        for header in &self.headers {
            if header.own_on_pieces || (header.credential && !home) {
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

/// Same scheme, host and port (the default port counts when none is
/// written). Another port is another server, and the same server over plain
/// HTTP is no place for what was given to it over HTTPS.
fn same_host(a: &Url, b: &Url) -> bool {
    a.scheme() == b.scheme()
        && a.host_str() == b.host_str()
        && a.port_or_known_default() == b.port_or_known_default()
}

/// Headers that identify the user to one site and must not travel to
/// another.
fn is_credential(name: &HeaderName) -> bool {
    ["cookie", "authorization", "proxy-authorization"].contains(&name.as_str())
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
    fn credentials_go_only_to_the_host_they_were_given_for() {
        let request = StreamRequest::new(url("https://media.example/show/index.m3u8"))
            .header("Cookie", "session=1")
            .header("Authorization", "Bearer abc")
            .header("Referer", "https://media.example/watch");
        let sender = sender(&request);

        let home = sent(sender.piece(&url("https://media.example/show/seg-1.ts"), None));
        assert!(has(&home, "cookie") && has(&home, "authorization") && has(&home, "referer"));

        for other in [
            "https://cdn.example/show/seg-1.ts",
            "http://media.example/show/seg-1.ts",
            "https://media.example:8443/show/seg-1.ts",
        ] {
            let away = sent(sender.piece(&url(other), None));
            assert!(!has(&away, "cookie"), "{other}");
            assert!(!has(&away, "authorization"), "{other}");
            assert!(has(&away, "referer"), "{other}");

            let playlist = sent(sender.playlist(&url(other)));
            assert!(!has(&playlist, "cookie"), "{other}");
            assert!(has(&playlist, "referer"), "{other}");
        }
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
