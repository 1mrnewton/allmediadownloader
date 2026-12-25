use std::sync::Arc;

use hyper_util::client::{
    legacy::connect::{HttpConnector, proxy::Tunnel},
    proxy::matcher::Matcher,
};
use tower_service::Service;
use url::Url;

/// How a proxy failed to open a connection to an `https` server. The type is
/// not exported, but it can be named as what [`Tunnel`] returns.
pub(crate) type TunnelError = <Tunnel<HttpConnector> as Service<http::Uri>>::Error;

/// How a proxy failed. See [`NetError::proxy_failure`](crate::NetError::proxy_failure).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ProxyFailure {
    /// No connection to the proxy itself: refused, host not found, timed out,
    /// or no secure connection to an `https://` proxy.
    Unreachable,
    /// The proxy wants a user name and password, or did not accept the ones it
    /// got (407). Asking again changes nothing, so this is never retried.
    LoginRequired,
    /// The proxy did not open a connection to an `https` site. Either it does
    /// not allow it, or it could not reach the site itself.
    Refused,
    /// The time allowed for connecting ran out on the way through the proxy to
    /// an `https` site. Which of the two was slow can't be told.
    TimedOut,
}

/// Which proxy a link goes through. `reqwest` follows the same rules, but its
/// errors don't say that a proxy was in between.
#[derive(Debug, Clone)]
pub(crate) struct Proxies(Arc<Matcher>);

impl Proxies {
    /// `configured` for every link. Without it, the proxies named in the
    /// environment (`HTTPS_PROXY`, `NO_PROXY`...), as `reqwest` does.
    pub(crate) fn new(configured: Option<&Url>) -> Self {
        Self(Arc::new(match configured {
            Some(proxy) => Matcher::builder().all(proxy.as_str().to_owned()).build(),
            None => Matcher::from_system(),
        }))
    }

    /// The address of the proxy for `url`, without its login.
    pub(crate) fn of(&self, url: &Url) -> Option<Url> {
        let proxy = self.0.intercept(&url.as_str().parse().ok()?)?;
        Url::parse(&proxy.uri().to_string()).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_the_proxy_without_its_login() {
        let proxy = Url::parse("http://someone:hunter2@proxy.example:3128").unwrap();
        let proxies = Proxies::new(Some(&proxy));
        for link in ["http://files.example/f", "https://a:b@files.example/f?x#y"] {
            let of = proxies.of(&Url::parse(link).unwrap());
            assert_eq!(of, Some(Url::parse("http://proxy.example:3128/").unwrap()));
        }
        let text = format!("{proxies:?}");
        assert!(
            !text.contains("someone") && !text.contains("hunter2"),
            "{text}"
        );
    }
}
