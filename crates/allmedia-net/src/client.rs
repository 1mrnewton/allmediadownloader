use std::{fmt, net::IpAddr, time::Duration};

use bytes::Bytes;
use reqwest::{
    ClientBuilder, Method, Request, RequestBuilder, Response, StatusCode,
    header::{CONTENT_TYPE, HeaderMap},
};
use tracing::{debug, warn};
use url::Url;

use crate::{
    HostLimiter, HostPermit, NetConfig, NetError, ProxyFailure, RetryPolicy, address,
    charset::decode_text,
    link::{ShortUrl, remove_login},
    proxy::Proxies,
    redirect::{self, Kept},
    retry::retry_after,
};

/// The shared HTTP client. Cheap to clone; clones share connections and limits.
#[derive(Debug, Clone)]
pub struct Net {
    client: reqwest::Client,
    /// For [`Net::send_once`]. Never uses a connection twice.
    once: reqwest::Client,
    proxies: Proxies,
    limiter: HostLimiter,
    retry: RetryPolicy,
}

impl Net {
    pub fn new(config: &NetConfig) -> Result<Self, NetError> {
        install_crypto_provider();
        let build = |builder: ClientBuilder| {
            let client = builder.build();
            client.map_err(|e| NetError::Config(e.to_string()))
        };
        let client = build(client_builder(config)?)?;
        let once = client_builder(config)?
            .dns_resolver(address::Resolver)
            // A connection that is open already was opened under another
            // rule, or under none. 0 also turns sharing one over HTTP/2 off.
            .pool_max_idle_per_host(0);
        Ok(Self {
            client,
            once: build(once)?,
            proxies: Proxies::new(config.proxy.as_ref()),
            limiter: HostLimiter::new(config.max_connections_per_host),
            retry: config.retry,
        })
    }

    /// The underlying client, for building requests.
    ///
    /// One that is also sent with it, and not with [`Net::send`], goes out
    /// without a host slot and is not retried. A `Referer` it carries then
    /// also goes to other sites it is redirected to.
    pub fn client(&self) -> &reqwest::Client {
        &self.client
    }

    pub fn limiter(&self) -> &HostLimiter {
        &self.limiter
    }

    pub fn request(&self, method: Method, url: Url) -> RequestBuilder {
        self.client.request(method, url)
    }

    pub fn get(&self, url: Url) -> RequestBuilder {
        self.request(Method::GET, url)
    }

    /// Builds and sends a request. See [`Net::send`].
    pub async fn send_builder(&self, builder: RequestBuilder) -> Result<NetResponse, NetError> {
        self.send(builder.build()?).await
    }

    /// Sends a request through the host limiter, retrying transient failures.
    ///
    /// Returns only 2xx responses; anything else becomes [`NetError::Status`].
    /// Use [`Net::send_any`] to read what the server says when it refuses.
    /// Requests with a streaming body can't be cloned and are sent once.
    /// [`RetryPolicy`] says which failures are retried for which method.
    ///
    /// Redirects are followed, up to [`NetConfig::max_redirects`]. A redirect
    /// to another origin (scheme, host or port) leaves behind what the first
    /// one was given: `Cookie`, `Authorization`, a login in the link and
    /// `Referer`. All other headers go along. Within the same origin nothing
    /// is left behind, and no `Referer` is added in either case.
    pub async fn send(&self, request: Request) -> Result<NetResponse, NetError> {
        let response = self.send_any(request).await?;
        match response.status_error() {
            None => Ok(response),
            Some(refused) => Err(refused),
        }
    }

    /// Builds and sends a request. See [`Net::send_any`].
    pub async fn send_builder_any(&self, builder: RequestBuilder) -> Result<NetResponse, NetError> {
        self.send_any(builder.build()?).await
    }

    /// Like [`Net::send`], with the same host slot and the same retries, but
    /// returns the last reply whatever its status, so the caller can read the
    /// headers and body of a refusal. Check [`NetResponse::status`] first.
    ///
    /// An `Err` means there is no such reply: the connection or the proxy
    /// failed, or the redirects were too many or led to a link that can't be
    /// fetched ([`NetError::BadRedirect`]).
    pub async fn send_any(&self, request: Request) -> Result<NetResponse, NetError> {
        let url = request.url().clone();
        let method = request.method().clone();
        let permit = self.limiter.acquire(&url).await?;

        let mut current = request;
        let mut attempt = 1;
        loop {
            // Keep a copy for the next attempt; `None` means this is the last
            // try (out of attempts, or the body can't be cloned).
            let next = if attempt < self.retry.max_attempts {
                current.try_clone()
            } else {
                None
            };

            let mut followed = 0;
            let result = self.follow(current, &mut followed).await;
            let next =
                next.filter(|_| RetryPolicy::repeats_after_redirect(&method) || followed == 0);

            let wait_headers: Option<HeaderMap> = match result {
                Ok((response, link)) => {
                    let status = response.status();
                    if next.is_none() || !RetryPolicy::repeats_after_status(&method, status) {
                        return Ok(NetResponse {
                            response,
                            url: link,
                            _permit: permit,
                        });
                    }
                    debug!(url = %ShortUrl(&url), %status, attempt, "retryable status");
                    Some(response.headers().clone())
                }
                Err(err) => {
                    if next.is_none() || !RetryPolicy::repeats_after_error(&method, &err) {
                        return Err(err);
                    }
                    warn!(url = %ShortUrl(&url), error = %err, attempt, "retryable transport error");
                    None
                }
            };

            let Some(next) = next else {
                unreachable!("checked above: no retry copy means we already returned");
            };
            tokio::time::sleep(self.retry.delay(attempt, wait_headers.as_ref())).await;
            current = next;
            attempt += 1;
        }
    }

    /// Sends `request` once: it is not retried, and a redirect is returned like
    /// any other reply. [`NetResponse::redirect`] says where it leads.
    ///
    /// For links from a source that must not decide where this machine
    /// connects to. `allowed` is asked about every address before a connection
    /// to it is opened: the one in the link, or each one that the host's name
    /// stands for. If it accepts none, nothing is sent and the result is
    /// [`NetError::AddressNotAllowed`]. Each request opens a connection of its
    /// own, because one that is open already may lead to another address.
    ///
    /// Through a proxy, only an address in the link itself is asked about. A
    /// name is looked up by the proxy, in the proxy's network.
    pub async fn send_once(
        &self,
        mut request: Request,
        allowed: fn(IpAddr) -> bool,
    ) -> Result<NetResponse, NetError> {
        let mut url = request.url().clone();
        url.set_fragment(None);
        remove_login(request.url_mut());

        if !address::is_allowed(&url, allowed) {
            return Err(NetError::AddressNotAllowed { url });
        }
        let rule = match self.proxies.of(&url) {
            None => allowed,
            // The only name looked up now is the proxy's.
            Some(_) => |_| true,
        };
        let permit = self.limiter.acquire(&url).await?;
        let reply = redirect::execute(&self.once, request, 0);
        let reply = address::guarded(rule, reply).await;
        match reply {
            Ok(response) => match self.proxy_login_error(&response) {
                Some(err) => Err(err),
                None => Ok(NetResponse {
                    response,
                    url,
                    _permit: permit,
                }),
            },
            Err(e) if address::is_refusal(&e) => Err(NetError::AddressNotAllowed { url }),
            Err(e) => Err(self.transport_error(e)),
        }
    }

    /// Sends `request` once, and on to wherever redirects lead. Returns the
    /// reply and the link it is from. `followed` counts the redirects, also
    /// when the result is an error.
    async fn follow(
        &self,
        mut request: Request,
        followed: &mut usize,
    ) -> Result<(Response, Url), NetError> {
        loop {
            let kept = Kept::of(&request);
            let mut link = request.url().clone();
            link.set_fragment(None);
            // A login a redirect put there. For an `http` link, the proxy
            // would get to read it.
            remove_login(request.url_mut());
            let response = redirect::execute(&self.client, request, *followed)
                .await
                .map_err(|e| self.transport_error(e))?;
            if let Some(err) = self.proxy_login_error(&response) {
                return Err(err);
            }
            let Some(to) = redirect::target(&response, &link) else {
                return Ok((response, link));
            };
            if !matches!(to.scheme(), "http" | "https") {
                return Err(NetError::BadRedirect { to });
            }
            let Some(next) = kept.redirected(response.status(), to) else {
                return Ok((response, link));
            };
            request = next;
            *followed += 1;
        }
    }

    /// A request that got no reply: the proxy's failure or the site's.
    fn transport_error(&self, e: reqwest::Error) -> NetError {
        match e.url().and_then(|url| self.proxies.of(url)) {
            Some(proxy) => NetError::through_proxy(e, proxy),
            None => e.into(),
        }
    }

    /// For an `http` link the proxy answers in place of the site when it wants
    /// a login. (For `https` it is asked for a connection first, and a 407 to
    /// that is a transport error.) Other refusals look the same as the site's.
    fn proxy_login_error(&self, response: &Response) -> Option<NetError> {
        if response.status() != StatusCode::PROXY_AUTHENTICATION_REQUIRED
            || response.url().scheme() != "http"
        {
            return None;
        }
        Some(NetError::Proxy {
            failure: ProxyFailure::LoginRequired,
            proxy: Box::new(self.proxies.of(response.url())?),
            source: None,
        })
    }
}

/// What all clients of a [`Net`] have in common.
fn client_builder(config: &NetConfig) -> Result<ClientBuilder, NetError> {
    let mut builder = reqwest::Client::builder()
        .user_agent(&config.user_agent)
        .connect_timeout(config.connect_timeout)
        .read_timeout(config.read_timeout)
        .redirect(redirect::policy(config.max_redirects))
        // It would be the previous link with its query, which can hold a
        // key, and in place of the one the caller set.
        .referer(false)
        // Per-host limits are enforced by `HostLimiter`; keep enough idle
        // connections around to reuse them all.
        .pool_max_idle_per_host(config.max_connections_per_host);

    if config.http1_only {
        builder = builder.http1_only();
    }
    if let Some(proxy) = &config.proxy {
        // `user:password@host:port` is read as a link of the scheme `user`.
        if proxy.cannot_be_a_base() {
            return Err(NetError::Config(
                "the proxy must be a link such as http://proxy.example:8080".into(),
            ));
        }
        // reqwest accepts others here, then fails every request.
        if !matches!(proxy.scheme(), "http" | "https") {
            return Err(NetError::Config(format!(
                "{}:// proxies are not supported, only http:// and https://",
                proxy.scheme()
            )));
        }
        let proxy = reqwest::Proxy::all(proxy.as_str())
            .map_err(|e| NetError::Config(format!("proxy {}: {e}", ShortUrl(proxy))))?;
        builder = builder.proxy(proxy);
    }
    Ok(builder)
}

/// Makes `ring` the process-wide rustls crypto provider. Safe to call many
/// times; if a provider is already installed (by us or by another crate), that
/// one stays.
fn install_crypto_provider() {
    let _ = rustls::crypto::ring::default_provider().install_default();
}

/// A failure while reading a body. `reqwest` doesn't always say of which link.
fn body_error(e: reqwest::Error, url: &Url) -> NetError {
    let e = match e.url() {
        Some(_) => e,
        None => e.with_url(url.clone()),
    };
    e.into()
}

/// A server's reply: always 2xx from [`Net::send`], any status from
/// [`Net::send_any`] and [`Net::send_once`]. Holds its host slot until dropped.
///
/// `Debug` names the link as [`shown`](crate::shown) does and leaves out the
/// headers, which can set cookies.
pub struct NetResponse {
    response: Response,
    url: Url,
    _permit: HostPermit,
}

impl fmt::Debug for NetResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NetResponse")
            .field("status", &self.status())
            .field("url", &ShortUrl(self.url()))
            .finish_non_exhaustive()
    }
}

impl NetResponse {
    pub fn status(&self) -> StatusCode {
        self.response.status()
    }

    pub fn headers(&self) -> &HeaderMap {
        self.response.headers()
    }

    /// Final URL after redirects. If the last redirect named a login
    /// (`https://user:password@host/`), it is in here. It was not sent.
    pub fn url(&self) -> &Url {
        &self.url
    }

    /// The link this reply redirects to, whatever its scheme. `None` if it is
    /// no redirect or names no link that can be read. Only [`Net::send_once`]
    /// returns redirects that can be followed.
    pub fn redirect(&self) -> Option<Url> {
        redirect::target(&self.response, &self.url)
    }

    /// The error [`Net::send`] gives for this reply, or `None` if it is a 2xx.
    /// For callers of [`Net::send_any`] that found nothing better to report.
    pub fn status_error(&self) -> Option<NetError> {
        let status = self.status();
        (!status.is_success()).then(|| NetError::Status {
            status,
            url: self.url().clone(),
        })
    }

    /// How long the server asks to wait before the next request
    /// (`Retry-After`, given in seconds or as a date). This is the server's
    /// own figure, not capped by [`RetryPolicy::max_delay`].
    pub fn retry_after(&self) -> Option<Duration> {
        retry_after(self.headers())
    }

    /// `Content-Length`, if the server sent one.
    pub fn content_length(&self) -> Option<u64> {
        self.response.content_length()
    }

    /// Next piece of the body, or `None` at the end. This is how the engine
    /// streams large files without holding them in memory.
    pub async fn chunk(&mut self) -> Result<Option<Bytes>, NetError> {
        match self.response.chunk().await {
            Ok(chunk) => Ok(chunk),
            Err(e) => Err(body_error(e, &self.url)),
        }
    }

    /// Whole body. Only for small responses (pages, API JSON).
    pub async fn bytes(self) -> Result<Bytes, NetError> {
        let bytes = self.response.bytes().await;
        bytes.map_err(|e| body_error(e, &self.url))
    }

    /// Whole body as text, in the encoding [`decode_text`] finds for it. Bytes
    /// that mean nothing in it become `U+FFFD`.
    pub async fn text(self) -> Result<String, NetError> {
        let content_type = self.headers().get(CONTENT_TYPE).cloned();
        let body = self.bytes().await?;
        Ok(decode_text(body.into(), content_type.as_ref()))
    }

    /// What arrives of the body within `wait`, as text (see [`decode_text`]).
    /// Reads up to `limit` bytes; the text they make can be three times as
    /// long.
    ///
    /// For the body of a refusal. It only explains a status that is known
    /// already, so when it breaks off or stalls, that must not hide the status
    /// behind an error of its own or keep the caller waiting.
    pub async fn text_within(mut self, wait: Duration, limit: usize) -> String {
        let mut body = Vec::new();
        let read = async {
            while let Ok(Some(chunk)) = self.chunk().await {
                let room = limit - body.len();
                body.extend_from_slice(&chunk[..chunk.len().min(room)]);
                if body.len() == limit {
                    break;
                }
            }
        };
        // Out of time: what came until then has to do.
        let _ = tokio::time::timeout(wait, read).await;
        decode_text(body, self.headers().get(CONTENT_TYPE))
    }
}
