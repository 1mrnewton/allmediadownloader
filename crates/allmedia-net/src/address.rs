//! Asking the caller before a connection to an address is opened.
//!
//! See [`Net::send_once`](crate::Net::send_once).

use std::{
    error::Error,
    fmt,
    net::{IpAddr, SocketAddr},
};

use hyper_util::client::legacy::connect::dns::GaiResolver;
use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use tower_service::Service;
use url::{Host, Url};

/// Says whether a connection to an address may be opened.
pub(crate) type Allowed = fn(IpAddr) -> bool;

tokio::task_local! {
    /// The rule for the request being sent in this task.
    static ALLOWED: Allowed;
}

/// Runs `request`, in which a name stands only for the addresses that
/// `allowed` accepts.
pub(crate) async fn guarded<F: Future>(allowed: Allowed, request: F) -> F::Output {
    ALLOWED.scope(allowed, request).await
}

/// Whether `allowed` accepts the address in `url`. `reqwest` connects to that
/// without asking [`Resolver`]. A name is left to it.
pub(crate) fn is_allowed(url: &Url, allowed: Allowed) -> bool {
    match url.host() {
        Some(Host::Ipv4(ip)) => allowed(ip.into()),
        Some(Host::Ipv6(ip)) => allowed(ip.into()),
        _ => true,
    }
}

/// Asks the system for the addresses of a name, as `reqwest` does by default,
/// and keeps those that the rule of the request accepts.
///
/// It is asked only when a connection is opened. So it belongs to a client
/// that opens one for every request.
pub(crate) struct Resolver;

impl Resolve for Resolver {
    fn resolve(&self, name: Name) -> Resolving {
        // Read here and not in the future, which may move to another task.
        // Should the rule ever get lost on the way, nothing is allowed.
        let allowed = ALLOWED.try_get().unwrap_or(|_| false);
        Box::pin(async move {
            let all = GaiResolver::new().call(name.as_str().parse()?).await?;
            let all: Vec<SocketAddr> = all.filter(|address| allowed(address.ip())).collect();
            if all.is_empty() {
                return Err(NotAllowed.into());
            }
            Ok(Box::new(all.into_iter()) as Addrs)
        })
    }
}

/// Whether `e` is the refusal of [`Resolver`].
pub(crate) fn is_refusal(e: &reqwest::Error) -> bool {
    std::iter::successors(e.source(), |e| (*e).source()).any(|e| e.is::<NotAllowed>())
}

#[derive(Debug)]
struct NotAllowed;

impl fmt::Display for NotAllowed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("none of the host's addresses is allowed")
    }
}

impl Error for NotAllowed {}
