use std::{error::Error, fmt, io, time::Duration};

use reqwest::{
    StatusCode,
    header::{InvalidHeaderName, InvalidHeaderValue},
};
use rustls::CertificateError;
use url::Url;

use crate::{
    ProxyFailure,
    link::{ShortUrl, remove_login, shown, unsigned},
    proxy::TunnelError,
};

/// Errors from the HTTP layer. Written by hand instead of with `thiserror` to
/// keep the dependency tree small.
///
/// Messages and `Debug` output name links without their query, because signed
/// links carry their key there and both end up in logs and bug reports.
#[non_exhaustive]
pub enum NetError {
    /// The client could not be built from the config (bad proxy URL, TLS setup).
    Config(String),
    /// The URL has no host, so it can't be fetched or rate-limited.
    NoHost(Url),
    /// Connection, TLS, timeout or body read failure. When made with `From`,
    /// the link inside has lost its query and login.
    Transport(reqwest::Error),
    /// The server answered with a non-success status (after any retries).
    /// The engine reacts to some of these, e.g. 403/410 trigger a link refresh.
    /// `url` is the full link, so don't log it.
    Status {
        status: StatusCode,
        /// Boxed like the proxy's address below.
        url: Box<Url>,
        /// How long the server asked to wait before the next request
        /// (`Retry-After`), whether or not the client did. Its own figure,
        /// which can be anything.
        retry_after: Option<Duration>,
    },
    /// The proxy failed, not the site: that one was never reached.
    Proxy {
        failure: ProxyFailure,
        /// The proxy's address, without its login. Boxed to keep the error,
        /// and with it every `Result` around it, small.
        proxy: Box<Url>,
        /// What went wrong below, if there is more to say. Without a link.
        source: Option<reqwest::Error>,
    },
    /// The server redirected to a link that is neither `http` nor `https`
    /// (`ftp://`, `magnet:`...). `to` is the full link, so don't log it.
    BadRedirect { to: Url },
    /// The request, or a redirect it got, would have gone to a link that is
    /// not `https`, and [`SendOptions::https_only`](crate::SendOptions::https_only)
    /// was set. That one was not sent. `url` is the full link, so don't log it.
    NotHttps { url: Url },
    /// None of the addresses of the link's host is one the caller of
    /// [`Net::send_once`](crate::Net::send_once) allows. Nothing was sent.
    /// `url` is the full link, so don't log it.
    AddressNotAllowed { url: Url },
}

impl NetError {
    /// How the proxy failed. `None` if this is not a failure of a proxy but,
    /// for example, of the site.
    ///
    /// For a request that was sent through [`Net::client`](crate::Net::client)
    /// directly, only a failure on the way to an `https` link is known to be
    /// the proxy's, and its message doesn't say which proxy.
    pub fn proxy_failure(&self) -> Option<ProxyFailure> {
        match self {
            Self::Proxy { failure, .. } => Some(*failure),
            Self::Transport(e) => tunnel_failure(e),
            _ => None,
        }
    }

    /// The link of the server that could not be reached, if that is what went
    /// wrong: its name was not found, or no connection to it was made in time
    /// or at all. For a proxy that could not be reached
    /// ([`NetError::proxy_failure`]) this is the proxy's address. Of the link
    /// only the server counts: the rest can be missing.
    ///
    /// `None` when somebody was there: a connection that broke off, also while
    /// it was being made secure, one that is not secure, a server that is
    /// silent, or an answer.
    ///
    /// One case looks like a server that is not there and is none: it takes the
    /// connection and then says nothing while that is to be made secure. The
    /// time for connecting ([`NetConfig::connect_timeout`]) covers both steps,
    /// and the error doesn't say in which of them it ran out.
    ///
    /// [`NetConfig::connect_timeout`]: crate::NetConfig::connect_timeout
    pub fn unreached(&self) -> Option<&Url> {
        match self {
            Self::Transport(e)
                if e.is_connect() && tunnel_failure(e).is_none() && !was_connected(e) =>
            {
                e.url()
            }
            Self::Proxy {
                failure: ProxyFailure::Unreachable,
                proxy,
                source,
            } if !source.as_ref().is_some_and(was_connected) => Some(proxy),
            _ => None,
        }
    }

    /// The connection was refused: the machine is most likely there, but
    /// nothing on it answers at that port. Goes with
    /// [`NetError::unreached`].
    pub fn is_refused_connection(&self) -> bool {
        let e = match self {
            Self::Transport(e) => Some(e),
            Self::Proxy { source, .. } => source.as_ref(),
            _ => None,
        };
        e.is_some_and(is_refused_connection)
    }

    /// The error of a request that went through `proxy`: the proxy's failure,
    /// or the site's if the proxy did its part.
    pub(crate) fn through_proxy(e: reqwest::Error, proxy: Url) -> Self {
        let https = e.url().is_some_and(is_https);
        let failure = match tunnel_failure(&e) {
            Some(failure) => failure,
            // For an `http` link, the only connection is the one to the proxy.
            None if e.is_connect() && !https => ProxyFailure::Unreachable,
            None if e.is_connect() && e.is_timeout() => ProxyFailure::TimedOut,
            None => return e.into(),
        };
        Self::Proxy {
            failure,
            proxy: Box::new(proxy),
            source: Some(e.without_url()),
        }
    }

    /// The status code, if the server answered at all.
    pub fn status(&self) -> Option<StatusCode> {
        match self {
            Self::Status { status, .. } => Some(*status),
            Self::Transport(e) => e.status(),
            _ => None,
        }
    }

    /// The full link that answered with an error status, after redirects.
    /// Messages leave out its query, so read the link from here and not from
    /// the text. It can hold secrets: don't log it.
    pub fn url(&self) -> Option<&Url> {
        match self {
            Self::Status { url, .. } => Some(url),
            _ => None,
        }
    }

    /// How long the server that answered with an error status asked to wait
    /// before the next request. If that is more than the client sits out
    /// ([`Net::sits_out`](crate::Net::sits_out)), it was not asked again.
    pub fn retry_after(&self) -> Option<Duration> {
        match self {
            Self::Status { retry_after, .. } => *retry_after,
            _ => None,
        }
    }

    /// The words for an answer that says that there are too many requests, for
    /// now: 429, or another one with a wait. They name the server and nothing
    /// else of the link.
    pub fn limit_words(&self) -> String {
        let host = self.url().and_then(Url::host_str);
        let host = host.unwrap_or("the server");
        match self.status() {
            Some(StatusCode::TOO_MANY_REQUESTS) | None => format!("{host} is limiting downloads"),
            Some(status) => {
                let status = status.as_u16();
                format!("{host} is too busy for now (it answered {status})")
            }
        }
    }

    /// The link probably expired or lost its signature. Worth re-extracting
    /// rather than failing the job.
    pub fn is_link_expired(&self) -> bool {
        matches!(
            self.status(),
            Some(StatusCode::FORBIDDEN | StatusCode::GONE | StatusCode::UNAUTHORIZED)
        )
    }
}

impl fmt::Display for NetError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Config(msg) => write!(f, "invalid network config: {msg}"),
            Self::NoHost(url) => write!(f, "URL has no host: {}", ShortUrl(url)),
            Self::Transport(e) => {
                write!(f, "network error: ")?;
                match (cause(e), e.url()) {
                    (Some(cause), Some(url)) => write!(f, "{cause} ({})", ShortUrl(url)),
                    (Some(cause), None) => f.write_str(&cause),
                    (None, _) => write!(f, "{}", Shortened(e)),
                }
            }
            Self::Status { status, url, .. } => {
                write!(f, "server returned {status} for {}", ShortUrl(url))
            }
            Self::Proxy {
                failure,
                proxy,
                source,
            } => {
                let name = format!("the proxy {}", HostAndPort(proxy));
                let what = proxy_cause(*failure, &name, is_https(proxy), source.as_ref());
                write!(f, "network error: {what}")
            }
            Self::BadRedirect { to } => write!(
                f,
                "network error: the server redirected to a link that can't be fetched ({})",
                ShortUrl(to)
            ),
            Self::NotHttps { url } => write!(
                f,
                "not sent: only https links are allowed here ({})",
                ShortUrl(url)
            ),
            Self::AddressNotAllowed { url } => write!(
                f,
                "not connected: the address of the server is not allowed ({})",
                ShortUrl(url)
            ),
        }
    }
}

impl fmt::Debug for NetError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Config(msg) => f.debug_tuple("Config").field(msg).finish(),
            Self::NoHost(url) => f.debug_tuple("NoHost").field(&ShortUrl(url)).finish(),
            Self::Transport(e) => f.debug_tuple("Transport").field(&Shortened(e)).finish(),
            Self::Status {
                status,
                url,
                retry_after,
            } => {
                let mut f = f.debug_struct("Status");
                f.field("status", status).field("url", &ShortUrl(url));
                if let Some(wait) = retry_after {
                    f.field("retry_after", wait);
                }
                f.finish()
            }
            Self::Proxy {
                failure,
                proxy,
                source,
            } => f
                .debug_struct("Proxy")
                .field("failure", failure)
                .field("proxy", &ShortUrl(proxy))
                .field("source", &source.as_ref().map(Shortened))
                .finish(),
            Self::BadRedirect { to } => f
                .debug_struct("BadRedirect")
                .field("to", &ShortUrl(to))
                .finish(),
            Self::NotHttps { url } => f
                .debug_struct("NotHttps")
                .field("url", &ShortUrl(url))
                .finish(),
            Self::AddressNotAllowed { url } => f
                .debug_struct("AddressNotAllowed")
                .field("url", &ShortUrl(url))
                .finish(),
        }
    }
}

impl Error for NetError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Transport(e) => Some(e),
            Self::Proxy { source, .. } => source.as_ref().map(|e| e as _),
            _ => None,
        }
    }
}

impl From<reqwest::Error> for NetError {
    fn from(mut e: reqwest::Error) -> Self {
        // reqwest prints this link in full.
        if let Some(url) = e.url_mut() {
            url.set_query(None);
            url.set_fragment(None);
            remove_login(url);
            if let Some(path) = unsigned(url.path()) {
                url.set_path(&path);
            }
        }
        Self::Transport(e)
    }
}

/// Prints an error of `reqwest` with the link in it cut short. `From` cuts the
/// link itself, but a [`NetError`] can also be put together by hand.
struct Shortened<'a>(&'a reqwest::Error);

impl fmt::Display for Shortened<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let text = self.0.to_string();
        match self.0.url() {
            Some(url) => f.write_str(&text.replace(url.as_str(), &shown(url))),
            None => f.write_str(&text),
        }
    }
}

impl fmt::Debug for Shortened<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let text = format!("{:?}", self.0);
        // There it stands in quotes, as a string of Rust.
        let quoted = |link: &str| format!("{link:?}");
        match self.0.url() {
            Some(url) => f.write_str(&text.replace(&quoted(url.as_str()), &quoted(&shown(url)))),
            None => f.write_str(&text),
        }
    }
}

/// What went wrong, in words for the user. `reqwest` itself only says which
/// step failed ("error sending request"); the reason is further down the chain
/// of sources. `None` when no reason is recognised.
fn cause(e: &reqwest::Error) -> Option<String> {
    if e.is_redirect() {
        return Some("too many redirects".into());
    }
    if let Some(failure) = tunnel_failure(e) {
        // Which one it is, and how it is spoken to, isn't known here.
        return Some(proxy_cause(failure, "the proxy", false, Some(e)));
    }
    if e.is_connect() {
        return no_connection(e, "server", e.url().is_some_and(is_https));
    }
    if e.is_timeout() {
        return Some("timed out waiting for the server".into());
    }
    if let Some(tls) = tls_failure(e, "server") {
        return Some(tls);
    }
    if e.is_builder() {
        let header = chain(e).find_map(|e| e.downcast_ref::<http::Error>());
        return Some(match header {
            Some(e) if e.is::<InvalidHeaderName>() => "invalid header name in the request".into(),
            Some(e) if e.is::<InvalidHeaderValue>() => "invalid header value in the request".into(),
            // Its scheme is not `http` or `https`, or it is far too long.
            _ => "the link can't be fetched".into(),
        });
    }

    let kind = innermost_io(e).map(io::Error::kind);
    let cut = kind.is_some_and(broke_off);
    let http = || chain(e).filter_map(|e| e.downcast_ref::<hyper::Error>());
    // A connection closed before the first byte of a reply has no `io::Error`
    // behind it, only hyper's own error.
    if cut || http().any(hyper::Error::is_incomplete_message) {
        return Some("the connection closed before the reply was complete".into());
    }
    // How hyper reports the sizes between the pieces of a chunked body, and
    // how the gzip decoder reports what is not gzip.
    let garbled = matches!(
        kind,
        Some(io::ErrorKind::InvalidInput | io::ErrorKind::InvalidData)
    );
    if http().any(|e| e.is_parse() || garbled) {
        return Some("the server's reply was not valid HTTP".into());
    }
    (e.is_decode() && garbled).then(|| "the server's reply could not be unpacked".into())
}

/// How a proxy failed to open the connection to an `https` site, if that is
/// what went wrong.
fn tunnel_failure(e: &reqwest::Error) -> Option<ProxyFailure> {
    let tunnel = chain(e).find_map(|e| e.downcast_ref::<TunnelError>())?;
    Some(match tunnel {
        TunnelError::ConnectFailed(_) => ProxyFailure::Unreachable,
        TunnelError::ProxyAuthRequired => ProxyFailure::LoginRequired,
        // It said no, hung up, or answered with something else than HTTP.
        _ => ProxyFailure::Refused,
    })
}

/// A proxy's failure in words. `name` stands for the proxy in the sentence,
/// and `secure` says whether the connection to it has to be.
fn proxy_cause(
    failure: ProxyFailure,
    name: &str,
    secure: bool,
    e: Option<&reqwest::Error>,
) -> String {
    match failure {
        ProxyFailure::Unreachable => match e.and_then(|e| no_connection(e, "proxy", secure)) {
            Some(why) => format!("{name} could not be reached: {why}"),
            None => format!("{name} could not be reached"),
        },
        ProxyFailure::LoginRequired => format!("{name} wants a valid user name and password"),
        ProxyFailure::Refused => format!("{name} refused to open the connection"),
        ProxyFailure::TimedOut => format!("timed out while connecting through {name}"),
    }
}

/// Why the connection to `peer` ("server" or "proxy") could not be made.
/// `secure`: it was to be a secure one.
fn no_connection(e: &reqwest::Error, peer: &str, secure: bool) -> Option<String> {
    if e.is_timeout() {
        return Some("timed out while connecting".into());
    }
    if e.is_dns() {
        return Some("host not found".into());
    }
    if let Some(tls) = tls_failure(e, peer) {
        return Some(tls);
    }
    let io = innermost_io(e)?;
    Some(match io.kind() {
        io::ErrorKind::ConnectionRefused => "connection refused".into(),
        // There was a connection, so this is the TLS handshake if there is
        // one. Without one, a server that resets the connection at once can
        // be noticed before `reqwest` counts it as made.
        kind if broke_off(kind) && secure => {
            format!("the secure connection (TLS) failed: the {peer} closed the connection")
        }
        kind if broke_off(kind) => format!("the {peer} closed the connection"),
        _ => format!("could not connect: {io}"),
    })
}

/// Whether somebody was there, though the step that failed is the one of
/// connecting: for `reqwest` making the connection secure is part of it.
fn was_connected(e: &reqwest::Error) -> bool {
    // Only what is connected can break off. A server that closes the
    // connection without having read all of the handshake resets it.
    let is_cut = |io: &io::Error| broke_off(io.kind());
    tls_failure(e, "server").is_some() || innermost_io(e).is_some_and(is_cut)
}

fn is_https(url: &Url) -> bool {
    url.scheme() == "https"
}

/// Whether this is the end of a connection that there was.
fn broke_off(kind: io::ErrorKind) -> bool {
    matches!(
        kind,
        io::ErrorKind::UnexpectedEof
            | io::ErrorKind::ConnectionReset
            | io::ErrorKind::ConnectionAborted
            | io::ErrorKind::BrokenPipe
    )
}

fn is_refused_connection(e: &reqwest::Error) -> bool {
    innermost_io(e).is_some_and(|e| e.kind() == io::ErrorKind::ConnectionRefused)
}

/// Whether a request that failed with `e` may have failed because the server
/// does not speak the version of HTTP it was sent with. `false` where the
/// server was not reached, or was reached and took too long.
pub(crate) fn may_be_the_version(e: &reqwest::Error) -> bool {
    !(e.is_builder()
        || e.is_redirect()
        || e.is_timeout()
        || e.is_dns()
        || tunnel_failure(e).is_some()
        || is_refused_connection(e))
}

/// Whether a request failed with `e` because the server said that it has none
/// of the versions of HTTP it was offered.
pub(crate) fn is_about_the_version(e: &reqwest::Error) -> bool {
    let alert = rustls::AlertDescription::NoApplicationProtocol;
    chain(e)
        .filter_map(|e| e.downcast_ref::<rustls::Error>())
        .any(|e| *e == rustls::Error::AlertReceived(alert))
}

/// What was wrong with the secure connection to `peer`.
fn tls_failure(e: &reqwest::Error, peer: &str) -> Option<String> {
    let tls = chain(e).find_map(|e| e.downcast_ref::<rustls::Error>())?;
    Some(match tls {
        rustls::Error::InvalidCertificate(e) => bad_certificate(e, peer),
        _ => format!("the secure connection (TLS) failed: {tls}"),
    })
}

/// The layers above wrap it as `ErrorKind::Other`.
fn innermost_io(e: &reqwest::Error) -> Option<&io::Error> {
    chain(e).filter_map(|e| e.downcast_ref()).last()
}

/// Why the certificate of `peer` was turned down.
fn bad_certificate(e: &CertificateError, peer: &str) -> String {
    use CertificateError as C;
    let what = match e {
        C::Expired | C::ExpiredContext { .. } => "has expired",
        C::NotValidYet | C::NotValidYetContext { .. } => "is not valid yet",
        C::NotValidForName | C::NotValidForNameContext { .. } => "is for another name",
        C::Revoked => "was revoked",
        C::UnknownIssuer => "is not trusted",
        // Here the check is the system's, which gives its reason in words only:
        // "“localhost” certificate is not trusted".
        C::Other(reason) if cfg!(any(windows, target_vendor = "apple")) => {
            return format!("the {peer}'s certificate was not accepted: {reason}");
        }
        _ => "is not valid",
    };
    format!("the {peer}'s certificate {what}")
}

/// Every error below `e`, outermost first. Looks inside `io::Error` too, whose
/// `source` skips the error it wraps.
fn chain<'a>(e: &'a reqwest::Error) -> impl Iterator<Item = &'a (dyn Error + 'static)> {
    fn below<'a>(e: &'a (dyn Error + 'static)) -> Option<&'a (dyn Error + 'static)> {
        match e.downcast_ref::<io::Error>().and_then(io::Error::get_ref) {
            Some(inner) => Some(inner),
            None => e.source(),
        }
    }
    std::iter::successors(e.source(), |e| below(*e))
}

/// Prints the host of a proxy, and its port unless it is the usual one.
struct HostAndPort<'a>(&'a Url);

impl fmt::Display for HostAndPort<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0.host_str().unwrap_or_default())?;
        match self.0.port() {
            Some(port) => write!(f, ":{port}"),
            None => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_message_has_no_query_or_login_but_the_field_keeps_them() {
        let url =
            Url::parse("https://me:hunter2@cdn.example.com/v.mp4?Signature=s3cr3t#t=1").unwrap();
        let err = NetError::Status {
            status: StatusCode::FORBIDDEN,
            url: Box::new(url.clone()),
            retry_after: None,
        };
        assert_eq!(
            err.to_string(),
            "server returned 403 Forbidden for https://cdn.example.com/v.mp4"
        );
        assert_eq!(err.url(), Some(&url));
        assert_eq!(NetError::Config("x".into()).url(), None);
    }

    #[test]
    fn certificate_faults_in_words() {
        use std::{sync::Arc, time::Duration};

        use rustls::{OtherError, pki_types::UnixTime};

        use super::CertificateError as C;

        let time = UnixTime::since_unix_epoch(Duration::from_secs(1_800_000_000));
        for (fault, words) in [
            (C::Expired, "the server's certificate has expired"),
            (
                C::ExpiredContext {
                    time,
                    not_after: UnixTime::since_unix_epoch(Duration::ZERO),
                },
                "the server's certificate has expired",
            ),
            (C::NotValidYet, "the server's certificate is not valid yet"),
            (
                C::NotValidForName,
                "the server's certificate is for another name",
            ),
            (C::Revoked, "the server's certificate was revoked"),
            (C::UnknownIssuer, "the server's certificate is not trusted"),
            (C::BadEncoding, "the server's certificate is not valid"),
        ] {
            assert_eq!(bad_certificate(&fault, "server"), words);
        }

        let reason = "“localhost” certificate is not trusted: -67843";
        let other = C::Other(OtherError(Arc::new(io::Error::other(reason))));
        let words = if cfg!(any(windows, target_vendor = "apple")) {
            format!("the server's certificate was not accepted: {reason}")
        } else {
            "the server's certificate is not valid".into()
        };
        assert_eq!(bad_certificate(&other, "server"), words);
    }

    /// Every way a link gets into an error, each with a link full of secrets,
    /// put there by hand: not even `From` had a chance to cut it.
    #[test]
    fn no_variant_prints_a_secret_of_its_link() {
        let link = Url::parse(
            "https://someone:hunter2@files.example/exp=17~hmac=k3y/v.mp4?Signature=s3cr3t#fr4gment",
        )
        .unwrap();
        let headless = Url::parse(
            "someone:hunter2@files.example/exp=17~hmac=k3y/v.mp4?Signature=s3cr3t#fr4gment",
        )
        .expect("a link of the scheme `someone`");
        let reply = http::Response::builder().status(404).body("").unwrap();
        // One that has words of ours, and one that is left to `reqwest`.
        let ours = || {
            reqwest::Request::try_from(http::Request::new(""))
                .unwrap_err()
                .with_url(link.clone())
        };
        let theirs = reqwest::Response::from(reply)
            .error_for_status()
            .unwrap_err()
            .with_url(link.clone());

        for e in [
            NetError::NoHost(headless.clone()),
            NetError::NoHost(link.clone()),
            NetError::Transport(ours()),
            NetError::Transport(theirs),
            NetError::from(ours()),
            NetError::Status {
                status: StatusCode::FORBIDDEN,
                url: Box::new(link.clone()),
                retry_after: None,
            },
            NetError::Proxy {
                failure: ProxyFailure::Refused,
                proxy: Box::new(link.clone()),
                source: Some(ours()),
            },
            NetError::BadRedirect { to: headless },
            NetError::BadRedirect { to: link.clone() },
            NetError::NotHttps { url: link.clone() },
        ] {
            for text in [e.to_string(), format!("{e:?}"), format!("{e:#?}")] {
                assert!(text.contains("files.example"), "{text}");
                assert!(text.contains("/.../v.mp4") || matches!(e, NetError::Proxy { .. }));
                for secret in [
                    "someone",
                    "hunter2",
                    "Signature",
                    "s3cr3t",
                    "fr4gment",
                    "k3y",
                ] {
                    assert!(!text.contains(secret), "{secret} in {text}");
                }
            }
        }
        // What is below it is an error of `reqwest`, which others may print.
        let below = NetError::from(ours());
        let below = below.source().expect("the cause").to_string();
        assert!(below.contains("https://files.example/.../v.mp4"), "{below}");
    }

    #[test]
    fn debug_output_has_no_query_or_login() {
        let status = NetError::Status {
            status: StatusCode::FORBIDDEN,
            url: Box::new(
                Url::parse("https://me:hunter2@cdn.example.com/v.mp4?Signature=s3cr3t").unwrap(),
            ),
            retry_after: None,
        };
        assert_eq!(
            format!("{status:?}"),
            "Status { status: 403, url: https://cdn.example.com/v.mp4 }"
        );
        let no_host = NetError::NoHost(Url::parse("data:x?key=s3cr3t").unwrap());
        assert_eq!(format!("{no_host:?}"), "NoHost(data:x)");
    }
}
