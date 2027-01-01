use std::{
    fmt,
    net::IpAddr,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant, SystemTime},
};

use bytes::Bytes;
use reqwest::{
    Certificate, Client, ClientBuilder, Method, Request, RequestBuilder, Response, StatusCode,
    Version,
    header::{CONTENT_TYPE, HeaderMap},
};
use tracing::{debug, info, warn};
use url::Url;

use crate::{
    HostLimiter, HostPermit, NetConfig, NetError, ProxyFailure, RetryPolicy, SendOptions, address,
    charset::decode_text,
    error::{is_about_the_version, may_be_the_version},
    limits::{LimitNotes, Limiting, Served},
    link::{ShortUrl, remove_login},
    options::Kind,
    proxy::Proxies,
    redirect::{self, Kept},
    retry::retry_after,
    unpack,
    versions::{No, Versions},
};

/// The shared HTTP client. Cheap to clone; clones share connections and limits.
#[derive(Debug, Clone)]
pub struct Net {
    /// For [`Net::client`].
    client: Client,
    /// For [`Net::send_once`]. Never uses a connection twice.
    once: Client,
    clients: Arc<Clients>,
    proxies: Proxies,
    limiter: HostLimiter,
    retry: RetryPolicy,
    /// See [`Net::answers`].
    answers: Arc<AtomicU64>,
    /// See [`Net::limited`].
    limits: LimitNotes,
}

impl Net {
    pub fn new(config: &NetConfig) -> Result<Self, NetError> {
        install_crypto_provider();
        let client = build(client_builder(config)?)?;
        let once = client_builder(config)?
            .dns_resolver(address::Resolver)
            // A connection that is open already was opened under another
            // rule, or under none. 0 also turns sharing one over HTTP/2 off.
            .pool_max_idle_per_host(0);
        Ok(Self {
            client,
            once: build(once)?,
            clients: Arc::new(Clients::new(config)),
            proxies: Proxies::new(config.proxy.as_ref()),
            limiter: HostLimiter::new(config.max_connections_per_host),
            retry: config.retry,
            answers: Arc::default(),
            limits: LimitNotes::default(),
        })
    }

    /// The client below, for building a request that [`Net::get`] and
    /// [`Net::request`] can't.
    ///
    /// Don't send with it. That goes around the rules here: no host slot, no
    /// cookies on the way, the failure of a proxy looks like the site's, and a
    /// redirect to another site takes along the `Referer` and the headers that
    /// [`SendOptions::for_origin`] would leave behind. Who wants a request to go
    /// out once has [`SendOptions::once`], who wants the body of a refusal
    /// [`Net::send_any_with`], and who follows redirects by themselves
    /// [`Net::send_once`].
    pub fn client(&self) -> &Client {
        &self.client
    }

    pub fn limiter(&self) -> &HostLimiter {
        &self.limiter
    }

    /// Whether a server that asks with `Retry-After` for this `wait` is asked
    /// again after it, as often as the [`RetryPolicy`] says. One that asks for
    /// more is left alone: its first refusal is the answer.
    pub fn sits_out(&self, wait: Duration) -> bool {
        wait <= self.retry.max_delay
    }

    /// The server that turned the latest request away with 429 or 503, and when
    /// it is asked again. `None` if it asked for more than is
    /// [sat out](Net::sits_out), for then it is not asked again, and for as long
    /// as another request is served: a [`NetResponse`] with a 2xx is there. Any
    /// other answer and every failure of a connection takes it back. So with
    /// one piece of work at a time it says what that waits for. All clones are
    /// one.
    pub fn limited(&self) -> Option<Limiting> {
        self.limits.now()
    }

    /// How many replies have come in by now, whatever they said, redirects and
    /// refusals included. All clones count together. If the number has grown,
    /// there was a server to talk to.
    ///
    /// Not counted is what [`Net::client`] is sent with.
    pub fn answers(&self) -> u64 {
        self.answers.load(Ordering::Relaxed)
    }

    fn count_answer(&self) {
        self.answers.fetch_add(1, Ordering::Relaxed);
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
    /// A server that asks for a longer wait than [`RetryPolicy::max_delay`] is
    /// not asked again either, and the error says how long that is.
    /// [`RetryPolicy`] says which failures are retried for which method.
    ///
    /// Redirects are followed, up to [`NetConfig::max_redirects`]. A redirect
    /// to another origin (scheme, host or port) leaves behind what was meant
    /// for the first one: the headers [`is_credential`] knows (`Cookie`,
    /// `Authorization`), a login in the link, `Referer`, and those the caller
    /// names with [`SendOptions::for_origin`] in [`Net::send_with`]. All
    /// other headers go along. Within the same origin nothing is left behind,
    /// and no `Referer` is added in either case.
    ///
    /// A cookie that a redirect sets goes along to the next link if that is on
    /// the same origin. See [`SendOptions::keep_cookies`] for more than that.
    ///
    /// [`is_credential`]: crate::is_credential
    pub async fn send(&self, request: Request) -> Result<NetResponse, NetError> {
        self.send_with(request, &SendOptions::default()).await
    }

    /// Like [`Net::send`], in the way `options` ask for.
    pub async fn send_with(
        &self,
        request: Request,
        options: &SendOptions,
    ) -> Result<NetResponse, NetError> {
        let response = self.send_any_with(request, options).await?;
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
        self.send_any_with(request, &SendOptions::default()).await
    }

    /// Like [`Net::send_any`], in the way `options` ask for.
    pub async fn send_any_with(
        &self,
        request: Request,
        options: &SendOptions,
    ) -> Result<NetResponse, NetError> {
        let url = request.url().clone();
        let method = request.method().clone();
        let permit = self.limiter.acquire(&url).await?;

        let mut current = request;
        let mut attempt = 1;
        loop {
            // Keep a copy for the next attempt; `None` means this is the last
            // try (out of attempts, or the body can't be cloned).
            let next = if attempt < self.retry.max_attempts && !options.once {
                current.try_clone()
            } else {
                None
            };

            let mut followed = 0;
            let result = self.follow(current, options, &mut followed).await;
            let next =
                next.filter(|_| RetryPolicy::repeats_after_redirect(&method) || followed == 0);

            let (next, wait) = match result {
                Ok(reply) => {
                    let status = reply.response.status();
                    let headers = reply.response.headers();
                    let next = next
                        .filter(|_| RetryPolicy::repeats_after_status(&method, status))
                        .zip(self.retry.delay(attempt, Some(headers)));
                    let wait = match &next {
                        Some((_, wait)) => Some(*wait),
                        // Whoever wanted it may ask again after that.
                        None => Some(retry_after(headers).unwrap_or_default())
                            .filter(|wait| !options.once && self.sits_out(*wait)),
                    };
                    self.limits.answered(&reply.link, status, wait);
                    let Some(next) = next else {
                        return Ok(NetResponse {
                            response: reply.response,
                            url: reply.link,
                            left_origin: reply.left_origin,
                            _served: status.is_success().then(|| self.limits.serve()),
                            _permit: permit,
                        });
                    };
                    debug!(url = %ShortUrl(&url), %status, attempt, "retryable status");
                    next
                }
                Err(err) => {
                    self.limits.clear();
                    let next = next
                        .filter(|_| {
                            !options.no_reconnect && RetryPolicy::repeats_after_error(&method, &err)
                        })
                        .zip(self.retry.delay(attempt, None));
                    let Some(next) = next else {
                        return Err(err);
                    };
                    warn!(url = %ShortUrl(&url), error = %err, attempt, "retryable transport error");
                    next
                }
            };
            tokio::time::sleep(wait).await;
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
                None => {
                    self.count_answer();
                    Ok(NetResponse {
                        response,
                        url,
                        left_origin: false,
                        _served: None,
                        _permit: permit,
                    })
                }
            },
            Err(e) if address::is_refusal(&e) => Err(NetError::AddressNotAllowed { url }),
            Err(e) => Err(self.transport_error(e)),
        }
    }

    /// Sends `request` once, and on to wherever redirects lead. `followed`
    /// counts the redirects, also when the result is an error.
    async fn follow(
        &self,
        mut request: Request,
        options: &SendOptions,
        followed: &mut usize,
    ) -> Result<Followed, NetError> {
        let mut left_origin = false;
        let cookies = options.cookies.clone().unwrap_or_default();
        loop {
            let mut link = request.url().clone();
            if options.https_only && link.scheme() != "https" {
                return Err(NetError::NotHttps { url: link });
            }
            let kept = Kept::of(&request);
            link.set_fragment(None);
            // A login a redirect put there. For an `http` link, the proxy
            // would get to read it.
            remove_login(request.url_mut());
            // After the copy for the next link was made, so they stay here.
            options.each_hop.add_to(&mut request);
            cookies.add_to(&mut request, SystemTime::now());
            let response = self.exchange(request, options.kind, *followed).await?;
            if let Some(err) = self.proxy_login_error(&response) {
                return Err(err);
            }
            self.count_answer();
            let to = redirect::target(&response, &link);
            let reply = Followed {
                response,
                link,
                left_origin,
            };
            let Some(to) = to else {
                return Ok(reply);
            };
            cookies.learn(&reply.link, reply.response.headers(), SystemTime::now());
            if !matches!(to.scheme(), "http" | "https") {
                return Err(NetError::BadRedirect { to });
            }
            left_origin |= to.origin() != reply.link.origin();
            let Some(next) = kept.redirected(reply.response.status(), to, options) else {
                return Ok(reply);
            };
            request = next;
            *followed += 1;
        }
    }

    /// Sends `request` with the client for this `kind` of reply, and returns
    /// the reply, also if it is a redirect.
    async fn exchange(
        &self,
        mut request: Request,
        kind: Kind,
        followed: usize,
    ) -> Result<Response, NetError> {
        let send = async |client: &Client, request| {
            let reply = redirect::execute(client, request, followed).await;
            reply.map_err(|e| self.transport_error(e))
        };
        let versions = &self.clients.versions;
        let origin = request.url().origin();
        // Only `https` leads to HTTP/2, so elsewhere a request has a
        // connection of its own in any case.
        let is_https = request.url().scheme() == "https";
        if kind != Kind::FilePart
            || !is_https
            || !versions.is_worth_insisting(&origin, Instant::now())
        {
            if kind == Kind::Page {
                unpack::offer(&mut request);
            }
            let reply = send(self.clients.shared()?, request).await?;
            if is_https {
                versions.chose(origin, reply.version());
            }
            return Ok(match kind {
                Kind::Page => unpack::unpacked(reply).await,
                Kind::File | Kind::FilePart => reply,
            });
        }

        let again = Kept::of(&request);
        let method = request.method().clone();
        let reply = send(self.clients.part()?, request).await;
        let no = match &reply {
            Ok(reply) if refuses_the_version(reply.status()) => No::Said,
            Err(NetError::Transport(e)) if is_about_the_version(e) => No::Said,
            Err(error @ NetError::Transport(e))
                if RetryPolicy::repeats_after_error(&method, error) && may_be_the_version(e) =>
            {
                No::HungUp
            }
            Ok(_) => {
                versions.http1_works(origin);
                return reply;
            }
            Err(_) => return reply,
        };
        let Some(request) = again.again() else {
            return reply;
        };
        // The server may have HTTP/2 only, or no room for another connection.
        // If the second try fails as well, that was not the reason, and the
        // first failure is as good.
        match send(self.clients.shared()?, request).await {
            Ok(second) if !refuses_the_version(second.status()) => {
                versions.chose(origin.clone(), second.version());
                if second.version() == Version::HTTP_2
                    && versions.http1_failed(origin, no, Instant::now())
                {
                    let url = ShortUrl(second.url());
                    info!(%url, ?no, "server refuses HTTP/1.1; parts of files share a connection");
                }
                Ok(second)
            }
            _ => reply,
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

/// Where a request ended that was sent on to wherever redirects led.
struct Followed {
    response: Response,
    /// The link the response is from.
    link: Url,
    /// One of the redirects led to another origin.
    left_origin: bool,
}

/// The clients that [`Net::send`] sends with. Each is made when it is first
/// needed.
#[derive(Debug)]
struct Clients {
    config: NetConfig,
    shared: OnceLock<Client>,
    part: OnceLock<Client>,
    versions: Versions,
}

impl Clients {
    fn new(config: &NetConfig) -> Self {
        Self {
            config: config.clone(),
            shared: OnceLock::new(),
            part: OnceLock::new(),
            versions: Versions::default(),
        }
    }

    /// For everything but a [`Kind::FilePart`] that needs the other. One for
    /// pages and files, so that a file can come over the connection that
    /// brought the page. So it is not this that unpacks pages: see
    /// [`unpack`].
    fn shared(&self) -> Result<&Client, NetError> {
        made(&self.shared, || Ok(client_builder(&self.config)?.no_gzip()))
    }

    /// Over HTTP/1.1 a connection carries one request at a time.
    fn part(&self) -> Result<&Client, NetError> {
        made(&self.part, || {
            Ok(client_builder(&self.config)?.no_gzip().http1_only())
        })
    }
}

/// The client in `place`, made first if there is none.
fn made(
    place: &OnceLock<Client>,
    builder: impl FnOnce() -> Result<ClientBuilder, NetError>,
) -> Result<&Client, NetError> {
    if let Some(client) = place.get() {
        return Ok(client);
    }
    let client = build(builder()?)?;
    // Of two that are made at the same moment, one is kept.
    Ok(place.get_or_init(|| client))
}

fn build(builder: ClientBuilder) -> Result<Client, NetError> {
    let client = builder.build();
    client.map_err(|e| NetError::Config(e.to_string()))
}

/// Whether a server says with this status that it won't speak the version of
/// HTTP it was asked with.
fn refuses_the_version(status: StatusCode) -> bool {
    matches!(
        status,
        StatusCode::HTTP_VERSION_NOT_SUPPORTED | StatusCode::UPGRADE_REQUIRED
    )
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
    if !config.trusted_certificates.is_empty() {
        let certificates = config.trusted_certificates.iter();
        let certificates: Result<Vec<_>, _> =
            certificates.map(|der| Certificate::from_der(der)).collect();
        let certificates = certificates.map_err(|e| NetError::Config(e.to_string()))?;
        builder = builder.tls_certs_only(certificates);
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
    left_origin: bool,
    /// See [`Net::limited`].
    _served: Option<Served>,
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

    /// Whether a redirect on the way here led to another origin than the one
    /// the request was made for, also if [`NetResponse::url`] is on that one
    /// again. What was meant for the first origin was then left behind
    /// ([`SendOptions::for_origin`]), and a request sent straight to this
    /// reply's link should not bring it either.
    pub fn left_origin(&self) -> bool {
        self.left_origin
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
            url: Box::new(self.url().clone()),
            retry_after: self.retry_after(),
        })
    }

    /// How long the server asks to wait before the next request
    /// (`Retry-After`, given in seconds or as a date). This is the server's
    /// own figure, also where it is more than [`RetryPolicy::max_delay`].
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
