use std::time::Duration;

use url::Url;

use crate::RetryPolicy;

/// User-Agent for plain downloads. Extractors override it per request when a
/// site needs to see a browser or a specific app client.
pub const DEFAULT_USER_AGENT: &str = concat!("AllMediaDownloader/", env!("CARGO_PKG_VERSION"));

/// Settings for the shared HTTP client. Built from user settings by `allmedia-core`.
#[derive(Debug, Clone)]
pub struct NetConfig {
    pub user_agent: String,
    /// Time allowed to open a TCP + TLS connection.
    pub connect_timeout: Duration,
    /// Longest gap allowed between two reads of a response body. There is no
    /// total timeout, because large downloads legitimately take hours.
    pub read_timeout: Duration,
    /// `http://`, `https://` or `socks5://` proxy for all traffic.
    pub proxy: Option<Url>,
    pub max_redirects: usize,
    /// Open connections allowed per host across all jobs.
    pub max_connections_per_host: usize,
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
            retry: RetryPolicy::default(),
        }
    }
}
