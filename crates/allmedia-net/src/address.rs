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
    /// The rule for the request being sent in this task, if it has one.
    static ALLOWED: Allowed;
}

/// Runs `request`, in which a name stands only for the addresses that
/// `allowed` accepts.
pub(crate) async fn guarded<F: Future>(allowed: Allowed, request: F) -> F::Output {
    ALLOWED.scope(allowed, request).await
}

/// Whether `allowed` accepts an address of `url`'s host. `look_up` is off for
/// a link that goes through a proxy, which looks the name up itself.
///
/// [`Resolver`] is asked only when a new connection is opened. This also
/// covers a request that would go over one that is open already.
pub(crate) async fn is_allowed(url: &Url, look_up: bool, allowed: Allowed) -> bool {
    match url.host() {
        Some(Host::Ipv4(ip)) => allowed(ip.into()),
        Some(Host::Ipv6(ip)) => allowed(ip.into()),
        // A name that can't be looked up is an error of its own when the
        // request is sent.
        Some(Host::Domain(name)) if look_up => match addresses(name).await {
            Ok(all) => all.iter().any(|address| allowed(address.ip())),
            Err(_) => true,
        },
        _ => true,
    }
}

/// Asks the system for the addresses of a name, as `reqwest` does by default,
/// and keeps those that the rule of the request accepts.
pub(crate) struct Resolver;

impl Resolve for Resolver {
    fn resolve(&self, name: Name) -> Resolving {
        // Read here and not in the future, which may move to another task.
        let allowed = ALLOWED.try_get().ok();
        Box::pin(async move {
            let mut all = addresses(name.as_str()).await?;
            if let Some(allowed) = allowed {
                all.retain(|address| allowed(address.ip()));
                if all.is_empty() {
                    return Err(NotAllowed.into());
                }
            }
            Ok(Box::new(all.into_iter()) as Addrs)
        })
    }
}

async fn addresses(name: &str) -> Result<Vec<SocketAddr>, Box<dyn Error + Send + Sync>> {
    Ok(GaiResolver::new().call(name.parse()?).await?.collect())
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
