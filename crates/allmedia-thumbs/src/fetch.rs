//! Getting one picture from a server that may mean harm.

use std::{
    net::IpAddr,
    time::{Duration, Instant},
};

use allmedia_net::{
    Method, Net, NetError, Request, StatusCode, Url,
    header::{
        ACCEPT, ACCEPT_ENCODING, CONNECTION, CONTENT_LENGTH, HOST, HeaderMap, HeaderName,
        HeaderValue, IF_MATCH, IF_MODIFIED_SINCE, IF_NONE_MATCH, IF_RANGE, IF_UNMODIFIED_SINCE,
        RANGE, TRANSFER_ENCODING,
    },
    is_private,
};
use tokio::time::timeout;
use tracing::debug;

use crate::{
    Limits, ThumbRequest,
    address::is_local,
    picture::{self, Format, Header},
    slots::Slots,
};

/// A picture that moved more often than this is not worth following.
const MOST_REDIRECTS: usize = 5;

/// What we can use. Some servers send AVIF to whoever says nothing.
const FORMATS: HeaderValue = HeaderValue::from_static("image/jpeg,image/png,image/webp,image/gif");

/// Headers that are never taken from a request: the reply has to be the whole
/// picture, in a format of ours, and one that the HTTP client can unpack.
const OURS: [HeaderName; 12] = [
    ACCEPT,
    ACCEPT_ENCODING,
    CONNECTION,
    CONTENT_LENGTH,
    HOST,
    IF_MATCH,
    IF_MODIFIED_SINCE,
    IF_NONE_MATCH,
    IF_RANGE,
    IF_UNMODIFIED_SINCE,
    RANGE,
    TRANSFER_ENCODING,
];

/// Where the pictures of a page may be.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Rule {
    /// Decides by the link alone. That also covers a request through a proxy,
    /// which looks names up itself.
    pub(crate) link: fn(&Url) -> bool,
    /// Decides about every address a connection would go to.
    pub(crate) address: fn(IpAddr) -> bool,
}

impl Rule {
    pub(crate) const PUBLIC_PAGE: Self = Self {
        link: |url| !is_local(url),
        address: |address| !is_private(address),
    };
    pub(crate) const LOCAL_PAGE: Self = Self {
        link: |_| true,
        address: |_| true,
    };
}

/// Why there is no picture.
#[derive(Debug)]
pub(crate) enum Refused {
    /// Neither `http` nor `https`.
    Link,
    /// The page may not send us there, as the link itself says.
    Address,
    TooManyRedirects,
    /// Any status but 200, and how long the server asks to wait.
    Status(StatusCode, Option<Duration>),
    TooManyBytes,
    NoPicture,
    /// What came is not a whole picture. The server did not say how long the
    /// file is, so it may have been cut on the way.
    PerhapsCut,
    /// More points than anybody should decode.
    TooManyPoints,
    TooSlow,
    /// There was no reply, or not all of it. Or the name of the host stands for
    /// addresses only that the page may not send us to. That can change: before
    /// one has logged in to a public Wi-Fi, it often gives every name an address
    /// of its own.
    Network(NetError),
}

impl Refused {
    /// How long the link is not asked again.
    pub(crate) fn wait(&self, limits: &Limits) -> Duration {
        match self {
            Self::Status(StatusCode::NOT_FOUND | StatusCode::GONE, _)
            | Self::Link
            | Self::Address
            | Self::TooManyRedirects
            | Self::TooManyBytes
            | Self::NoPicture
            | Self::TooManyPoints => limits.gone_for,
            Self::Status(_, asked) => asked
                .unwrap_or_default()
                .min(limits.gone_for)
                .max(limits.refused_for),
            Self::PerhapsCut | Self::TooSlow => limits.refused_for,
            Self::Network(_) => limits.failed_for,
        }
    }
}

impl From<NetError> for Refused {
    fn from(e: NetError) -> Self {
        match e {
            NetError::AddressNotAllowed { url } if url.domain().is_none() => Self::Address,
            e => Self::Network(e),
        }
    }
}

/// What one request leads to.
enum Step {
    Picture(Header, Vec<u8>),
    Redirect(Url),
}

/// Gets the picture behind `request` and what its headers say.
pub(crate) async fn fetch(
    net: &Net,
    request: &ThumbRequest,
    rule: Rule,
    slots: &Slots,
    limits: &Limits,
) -> Result<(Header, Vec<u8>), Refused> {
    let mut left = limits.time;
    // The client makes a header of a login in the link.
    let mut request = net
        .get(request.url.clone())
        .headers(headers(&request.headers))
        .build()
        .map_err(|_| Refused::Link)?;

    for _ in 0..=MOST_REDIRECTS {
        let url = request.url().clone();
        let Some(host) = url.host_str().filter(|_| is_http(&url)) else {
            return Err(Refused::Link);
        };
        if !(rule.link)(&url) {
            return Err(Refused::Address);
        }
        request.headers_mut().insert(ACCEPT, FORMATS);
        let headers = request.headers().clone();

        // Between two requests no place is held, so that nobody who waits for
        // one can hold up another who waits.
        let of_host = slots.of_host(host).await;
        // The app's downloads may fill the host up. That is no fault of the
        // server, so the clock does not run yet, and other hosts could use the
        // place that is taken last.
        let connection = net.limiter().acquire(&url).await?;
        let of_all = slots.of_all().await;
        let started = Instant::now();
        let reply = connection.offer(ask(net, request, rule, limits));
        let step = timeout(left, reply).await;
        left = left.saturating_sub(started.elapsed());
        drop((of_all, of_host));

        let to = match step.map_err(|_| Refused::TooSlow)?? {
            Step::Picture(header, picture) => return Ok((header, picture)),
            Step::Redirect(to) => to,
        };
        // Headers that were left behind once don't come back.
        let same_origin = to.origin() == url.origin();
        request = Request::new(Method::GET, to);
        if same_origin {
            *request.headers_mut() = headers;
        }
    }
    Err(Refused::TooManyRedirects)
}

fn is_http(url: &Url) -> bool {
    matches!(url.scheme(), "http" | "https")
}

/// The headers of a request that may be sent as they are.
fn headers(given: &[(String, String)]) -> HeaderMap {
    let mut headers = HeaderMap::new();
    for (name, value) in given {
        let header = HeaderName::try_from(name).ok().zip(value.parse().ok());
        match header {
            Some((name, _)) if OURS.contains(&name) => {}
            Some((name, value)) => {
                headers.append(name, value);
            }
            None => debug!("a header for a picture can't be sent"),
        }
    }
    headers
}

/// Sends one request and reads the reply, as far as it is worth it.
async fn ask(net: &Net, request: Request, rule: Rule, limits: &Limits) -> Result<Step, Refused> {
    let mut reply = net.send_once(request, rule.address).await?;
    if let Some(to) = reply.redirect() {
        return Ok(Step::Redirect(to));
    }
    if reply.status() != StatusCode::OK {
        return Err(Refused::Status(reply.status(), reply.retry_after()));
    }
    let most = limits.file_bytes;
    // If it is known and less arrives, that is an error of the connection.
    let length = reply.content_length();
    if length.is_some_and(|n| n > most as u64) {
        return Err(Refused::TooManyBytes);
    }

    let mut picture = Vec::new();
    let mut known = false;
    while let Some(chunk) = reply.chunk().await? {
        if chunk.len() > most - picture.len() {
            return Err(Refused::TooManyBytes);
        }
        picture.extend_from_slice(&chunk);
        // Of a page of HTML, the first bytes are enough.
        if !known && picture.len() >= Format::KNOWN_AFTER {
            Format::of(&picture).ok_or(Refused::NoPicture)?;
            known = true;
        }
    }
    let header = picture::read(&picture).ok_or(match length {
        Some(_) => Refused::NoPicture,
        None => Refused::PerhapsCut,
    })?;
    if header.longest_side > limits.side || header.points > limits.points {
        return Err(Refused::TooManyPoints);
    }
    Ok(Step::Picture(header, picture))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn how_long_a_link_is_left_alone() {
        let limits = Limits::default();
        let secs = Duration::from_secs;
        let wait = |refused: Refused| refused.wait(&limits);
        let status = |status, asked| wait(Refused::Status(status, asked));

        assert_eq!(status(StatusCode::NOT_FOUND, None), limits.gone_for);
        assert_eq!(status(StatusCode::GONE, Some(secs(1))), limits.gone_for);
        for other in [
            StatusCode::FORBIDDEN,
            StatusCode::TOO_MANY_REQUESTS,
            StatusCode::INTERNAL_SERVER_ERROR,
            StatusCode::SERVICE_UNAVAILABLE,
        ] {
            assert_eq!(status(other, None), limits.refused_for);
            assert_eq!(status(other, Some(secs(1))), limits.refused_for);
            assert_eq!(status(other, Some(secs(900))), secs(900));
            assert_eq!(status(other, Some(secs(1_000_000))), limits.gone_for);
        }
        assert!(limits.gone_for > limits.refused_for);
        assert_eq!(wait(Refused::NoPicture), limits.gone_for);
        assert_eq!(wait(Refused::PerhapsCut), limits.refused_for);
        assert_eq!(wait(Refused::TooSlow), limits.refused_for);

        let not_allowed = |link: &str| {
            let url = Url::parse(link).unwrap();
            wait(NetError::AddressNotAllowed { url }.into())
        };
        assert_eq!(not_allowed("http://10.0.0.1/a.jpg"), limits.gone_for);
        assert_eq!(not_allowed("http://[fe80::1]/a.jpg"), limits.gone_for);
        assert_eq!(not_allowed("https://i.example/a.jpg"), limits.failed_for);
    }

    #[test]
    fn headers_that_would_change_the_reply_are_left_out() {
        let given = [
            ("Referer", "https://page.example/"),
            ("cookie", "a=1"),
            ("Cookie", "b=2"),
            ("Accept", "image/avif"),
            ("accept-encoding", "br"),
            ("Range", "bytes=0-99"),
            ("If-None-Match", "\"1\""),
            ("Host", "other.example"),
            ("two words", "x"),
            ("X-Line", "a\r\nInjected: 1"),
        ];
        let given = given.map(|(name, value)| (name.to_owned(), value.to_owned()));
        let headers = headers(&given);
        let names: Vec<&str> = headers.keys().map(HeaderName::as_str).collect();
        assert_eq!(headers.len(), 3);
        assert!(names.contains(&"referer") && names.contains(&"cookie"));
    }
}
