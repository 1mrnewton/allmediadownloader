use std::{fmt, time::Duration};

use url::Url;

use crate::{RetryPolicy, link::ShortUrl};

/// User-Agent for plain downloads. Extractors override it per request when a
/// site needs to see a browser or a specific app client.
pub const DEFAULT_USER_AGENT: &str = concat!("AllMediaDownloader/", env!("CARGO_PKG_VERSION"));

/// Settings for the shared HTTP client. Built from user settings by `allmedia-core`.
///
/// `Debug` leaves out the proxy's user name and password, so the settings can
/// be logged.
#[derive(Clone)]
pub struct NetConfig {
    pub user_agent: String,
    /// Time allowed to open a TCP + TLS connection.
    pub connect_timeout: Duration,
    /// Longest gap allowed between two reads of a response body. There is no
    /// total timeout, because large downloads legitimately take hours.
    pub read_timeout: Duration,
    /// `http://` or `https://` proxy for all traffic. Any other scheme is
    /// refused by [`Net::new`](crate::Net::new); SOCKS is not supported yet.
    /// Without one, the proxies named in the environment are used
    /// (`HTTPS_PROXY`, `HTTP_PROXY`, `ALL_PROXY`, except for `NO_PROXY`).
    pub proxy: Option<Url>,
    pub max_redirects: usize,
    /// Open connections allowed per host across all jobs.
    pub max_connections_per_host: usize,
    /// Never use HTTP/2. Off by default.
    ///
    /// Over HTTP/2 all requests to a host share one TCP connection, so a file
    /// fetched in eight parts still travels over a single connection. Where a
    /// server limits the speed of each connection, that gains nothing. With
    /// this on, every request in progress has a connection of its own.
    ///
    /// Not needed for the parts of one file: see
    /// [`SendOptions::file_part`](crate::SendOptions::file_part).
    pub http1_only: bool,
    /// The certificates to trust, in place of those of the system. Each is
    /// one certificate in DER form. Empty, the default: the system's.
    pub trusted_certificates: Vec<Vec<u8>>,
    pub retry: RetryPolicy,
}

impl Default for NetConfig {
    fn default() -> Self {
        Self {
            user_agent: DEFAULT_USER_AGENT.to_owned(),
            connect_timeout: Duration::from_secs(15),
            read_timeout: Duration::from_secs(30),
            proxy: None,
            max_redirects: 10,
            max_connections_per_host: 16,
            http1_only: false,
            trusted_certificates: Vec::new(),
            retry: RetryPolicy::default(),
        }
    }
}

impl fmt::Debug for NetConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Taken apart, so that a new field can't be forgotten here.
        let Self {
            user_agent,
            connect_timeout,
            read_timeout,
            proxy,
            max_redirects,
            max_connections_per_host,
            http1_only,
            trusted_certificates,
            retry,
        } = self;
        let proxy = proxy.as_ref().map(ShortUrl);
        f.debug_struct("NetConfig")
            .field("user_agent", user_agent)
            .field("connect_timeout", connect_timeout)
            .field("read_timeout", read_timeout)
            .field("proxy", &proxy)
            .field("max_redirects", max_redirects)
            .field("max_connections_per_host", max_connections_per_host)
            .field("http1_only", http1_only)
            // Their number says enough.
            .field("trusted_certificates", &trusted_certificates.len())
            .field("retry", retry)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_output_hides_the_login_of_the_proxy() {
        for proxy in [
            "http://someone:hunter2@proxy.example:8080",
            "https://someone:hunter2@proxy.example:8080/?k=hunter2#someone",
            "socks5://someone:hunter2@proxy.example:8080",
            // Without a scheme, `someone` is read as one.
            "someone:hunter2@proxy.example:8080",
        ] {
            let config = NetConfig {
                proxy: Some(Url::parse(proxy).unwrap()),
                ..NetConfig::default()
            };
            let text = format!("{config:?}");
            assert!(text.contains("proxy.example:8080"), "{text}");
            assert!(
                !text.contains("someone") && !text.contains("hunter2"),
                "{text}"
            );
        }
        let text = format!("{:?}", NetConfig::default());
        assert!(text.contains("proxy: None"), "{text}");
    }
}
