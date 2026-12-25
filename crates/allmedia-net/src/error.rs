use std::{error::Error, fmt, io};

use hyper_util::client::legacy::connect::{HttpConnector, proxy::Tunnel};
use reqwest::{
    StatusCode,
    header::{InvalidHeaderName, InvalidHeaderValue},
};
use rustls::CertificateError;
use tower_service::Service;
use url::Url;

/// How a proxy failed to open a connection to an `https` server. The type is
/// not exported, but it can be named as what [`Tunnel`] returns.
type TunnelError = <Tunnel<HttpConnector> as Service<http::Uri>>::Error;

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
    Status { status: StatusCode, url: Url },
}

impl NetError {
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
                    (None, _) => e.fmt(f),
                }
            }
            Self::Status { status, url } => {
                write!(f, "server returned {status} for {}", ShortUrl(url))
            }
        }
    }
}

impl fmt::Debug for NetError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Config(msg) => f.debug_tuple("Config").field(msg).finish(),
            Self::NoHost(url) => f
                .debug_tuple("NoHost")
                .field(&format_args!("{}", ShortUrl(url)))
                .finish(),
            Self::Transport(e) => f.debug_tuple("Transport").field(e).finish(),
            Self::Status { status, url } => f
                .debug_struct("Status")
                .field("status", status)
                .field("url", &format_args!("{}", ShortUrl(url)))
                .finish(),
        }
    }
}

impl Error for NetError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Transport(e) => Some(e),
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
            // These fail only for links without a host, which have no login.
            let _ = url.set_username("");
            let _ = url.set_password(None);
        }
        Self::Transport(e)
    }
}

/// What went wrong, in words for the user. `reqwest` itself only says which
/// step failed ("error sending request"); the reason is further down the chain
/// of sources. `None` when no reason is recognised.
fn cause(e: &reqwest::Error) -> Option<String> {
    if e.is_redirect() {
        return Some("too many redirects".into());
    }
    if e.is_timeout() {
        return Some(if e.is_connect() {
            "timed out while connecting".into()
        } else {
            "timed out waiting for the server".into()
        });
    }
    if e.is_dns() {
        return Some("host not found".into());
    }
    if let Some(tls) = chain(e).find_map(|e| e.downcast_ref::<rustls::Error>()) {
        return Some(match tls {
            rustls::Error::InvalidCertificate(e) => bad_certificate(e),
            _ => format!("the secure connection (TLS) failed: {tls}"),
        });
    }
    if e.is_builder() {
        let header = chain(e).find_map(|e| e.downcast_ref::<http::Error>())?;
        return if header.is::<InvalidHeaderName>() {
            Some("invalid header name in the request".into())
        } else if header.is::<InvalidHeaderValue>() {
            Some("invalid header value in the request".into())
        } else {
            None
        };
    }

    // The innermost one: the layers above wrap it as `ErrorKind::Other`.
    let io = chain(e)
        .filter_map(|e| e.downcast_ref::<io::Error>())
        .last();
    let kind = io.map(io::Error::kind);
    let tunnel = chain(e).find(|e| e.is::<TunnelError>());
    if tunnel.is_some_and(|e| e.source().is_none()) {
        // It answered, but not with a connection. The usual reason is a 407;
        // which one it was can't be told apart by type.
        return Some(
            "the proxy did not open the connection; it may need a user name and password".into(),
        );
    }
    if e.is_connect() {
        let https = e.url().is_some_and(|url| url.scheme() == "https");
        return match (kind?, io?) {
            (io::ErrorKind::ConnectionRefused, _) => Some("connection refused".into()),
            // TCP connects without reading, so this is the TLS handshake.
            (io::ErrorKind::UnexpectedEof, _) if https => {
                Some("the secure connection (TLS) failed: the server closed the connection".into())
            }
            (_, io) => Some(format!("could not connect: {io}")),
        };
    }
    let cut = matches!(
        kind,
        Some(
            io::ErrorKind::UnexpectedEof
                | io::ErrorKind::ConnectionReset
                | io::ErrorKind::ConnectionAborted
                | io::ErrorKind::BrokenPipe
        )
    );
    // A connection closed before the first byte of a reply has no `io::Error`
    // behind it, only hyper's own error.
    let no_reply = || {
        chain(e)
            .filter_map(|e| e.downcast_ref::<hyper::Error>())
            .any(hyper::Error::is_incomplete_message)
    };
    (cut || no_reply()).then(|| "the connection closed before the reply was complete".into())
}

/// Why a server's certificate was turned down.
fn bad_certificate(e: &CertificateError) -> String {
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
            return format!("the server's certificate was not accepted: {reason}");
        }
        _ => "is not valid",
    };
    format!("the server's certificate {what}")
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

/// Prints a link as scheme, host and path: enough to recognise it, without
/// the parts that can hold secrets (query, fragment, user name, password).
pub(crate) struct ShortUrl<'a>(pub(crate) &'a Url);

impl fmt::Display for ShortUrl<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self(url) = self;
        write!(f, "{}:", url.scheme())?;
        if let Some(host) = url.host_str() {
            write!(f, "//{host}")?;
        }
        if let Some(port) = url.port() {
            write!(f, ":{port}")?;
        }
        f.write_str(url.path())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn short(url: &str) -> String {
        ShortUrl(&Url::parse(url).unwrap()).to_string()
    }

    #[test]
    fn short_url_leaves_out_what_can_be_secret() {
        assert_eq!(
            short("https://me:pass@cdn.example.com:8443/a/b.mp4?sig=abc#t=1"),
            "https://cdn.example.com:8443/a/b.mp4"
        );
        assert_eq!(short("http://[::1]:80/x?y"), "http://[::1]/x");
        assert_eq!(
            short("magnet:?xt=urn:btih:1&tr=http://t/?passkey=2"),
            "magnet:"
        );
    }

    #[test]
    fn status_message_has_no_query_or_login_but_the_field_keeps_them() {
        let url =
            Url::parse("https://me:hunter2@cdn.example.com/v.mp4?Signature=s3cr3t#t=1").unwrap();
        let err = NetError::Status {
            status: StatusCode::FORBIDDEN,
            url: url.clone(),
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
            assert_eq!(bad_certificate(&fault), words);
        }

        let reason = "“localhost” certificate is not trusted: -67843";
        let other = C::Other(OtherError(Arc::new(io::Error::other(reason))));
        let words = if cfg!(any(windows, target_vendor = "apple")) {
            format!("the server's certificate was not accepted: {reason}")
        } else {
            "the server's certificate is not valid".into()
        };
        assert_eq!(bad_certificate(&other), words);
    }

    #[test]
    fn debug_output_has_no_query_or_login() {
        let status = NetError::Status {
            status: StatusCode::FORBIDDEN,
            url: Url::parse("https://me:hunter2@cdn.example.com/v.mp4?Signature=s3cr3t").unwrap(),
        };
        assert_eq!(
            format!("{status:?}"),
            "Status { status: 403, url: https://cdn.example.com/v.mp4 }"
        );
        let no_host = NetError::NoHost(Url::parse("data:x?key=s3cr3t").unwrap());
        assert_eq!(format!("{no_host:?}"), "NoHost(data:x)");
    }
}
