//! Local HTTP/1.1 servers for AMD tests, written by hand to avoid a
//! mock-server dependency.
//!
//! - [`serve`]: a file server with `Range` support that can be told, while a
//!   download runs, to throttle, drop connections, change or replace its
//!   file, expire its link, redirect, ask for a password, and cap
//!   connections. A [`Gate`] holds transfers part-way until the test has
//!   done what has to happen in the middle of a download. The server can
//!   have several files at once, also one of unknown length, counts
//!   connections and bytes per path, and records every request it receives.
//! - [`serve_pages`] and [`serve_pages_logged`]: fixed responses by path, for
//!   code that reads pages and APIs.
//!
//! The README lists every knob.

#![allow(clippy::unwrap_used, missing_debug_implementations)]

use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU16, AtomicU64, AtomicUsize, Ordering},
    },
    time::Duration,
};

use allmedia_net::Url;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::watch,
};

/// Deterministic test content: byte `i` is `(i * 31 + 7) % 251`.
pub fn body(len: usize) -> Vec<u8> {
    body_salted(len, 0)
}

/// Like [`body`], shifted by `salt`: byte `i` is `(i * 31 + 7 + salt) % 251`.
/// With a salt between 1 and 250 every byte differs from [`body`] at the
/// same offset, so a test notices bytes that came from the wrong file.
pub fn body_salted(len: usize, salt: usize) -> Vec<u8> {
    (0..len)
        .map(|i| ((i * 31 + 7 + salt) % 251) as u8)
        .collect()
}

/// How a file server starts. Build it with [`ServerConfig::new`] and struct
/// update syntax; everything that can change later is in [`State`].
pub struct ServerConfig {
    /// Size of the file in bytes.
    pub len: usize,
    /// Honour `Range` requests (on by default).
    pub ranges: bool,
    /// Delay after each 16 KiB written.
    pub chunk_delay: Duration,
    /// A `Content-Disposition` header for the main file.
    pub content_disposition: Option<String>,
}

impl ServerConfig {
    pub fn new(len: usize) -> Self {
        Self {
            len,
            ranges: true,
            chunk_delay: Duration::ZERO,
            content_disposition: None,
        }
    }
}

/// Live knobs and counters, shared with the test.
#[derive(Default)]
pub struct State {
    /// The file's `ETag`, quotes included (`"v1"` at start). Empty: the
    /// header is not sent.
    pub etag: Mutex<String>,
    /// The file's `Last-Modified` date, e.g. `Wed, 21 Oct 2015 07:28:00 GMT`.
    /// Empty (the default): the header is not sent.
    pub last_modified: Mutex<String>,
    /// A range request with an `If-Range` that matches neither the ETag nor
    /// the `Last-Modified` date gets `200` and the whole file, as HTTP says.
    /// Set this to answer `206` anyway, like servers that ignore `If-Range`.
    pub ignore_if_range: AtomicBool,
    /// Only this path is served; anything else gets `expired_status`.
    /// Connections on an old path are cut at their next chunk, unless
    /// `expired_run_on` is set.
    pub valid_path: Mutex<String>,
    /// The status of a request for a path that is not `valid_path`: 403 (at
    /// start), 401 or 410.
    pub expired_status: AtomicU16,
    /// Transfers that were open when `valid_path` changed go on to their
    /// end, like on servers that check a link only when it is asked for.
    pub expired_run_on: AtomicBool,
    /// If set, the main file claims to have this many bytes: as the total in
    /// `Content-Range`, and as the `Content-Length` of a `200`. Only the
    /// real bytes are sent. For a file too large to exist in a test.
    pub announced_len: AtomicU64,
    /// The next N range responses are cut after `drop_after` bytes
    /// (`usize::MAX`: every one). The 1-byte probe counts as one.
    pub drops_left: AtomicUsize,
    /// Body bytes a cut response still delivers. 0: headers, then nothing.
    pub drop_after: AtomicUsize,
    /// Delay after each 16 KiB written.
    pub chunk_delay_ms: AtomicU64,
    /// Requests received.
    pub requests: AtomicUsize,
    /// Requests with a `Range` header, while ranges are on.
    pub range_requests: AtomicUsize,
    /// Body bytes written to sockets.
    pub bytes_served: AtomicU64,
    /// Body transfers in flight.
    pub active: AtomicUsize,
    /// The most body transfers in flight at once.
    pub max_active: AtomicUsize,
    /// Off: `Range` is ignored and every answer is a `200`.
    pub ranges: AtomicBool,
    /// Every `Range` header received, in order.
    pub range_log: Mutex<Vec<String>>,
    /// Extra delay per chunk for responses whose range starts at byte 0
    /// (other than the 1-byte probe): simulates one slow connection.
    pub slow_first_ms: AtomicU64,
    /// Delay before sending headers of any non-probe response: simulates a
    /// server that is slow to answer.
    pub header_delay_ms: AtomicU64,
    /// If set, range requests beyond this many concurrent body transfers are
    /// refused with `cap_status`, like servers that cap connections per
    /// client. The 1-byte probe is always let in, but takes a place.
    pub max_conns: AtomicUsize,
    /// The status of a request refused because of `max_conns`: 429 (at
    /// start), 503 and 403 are what servers use.
    pub cap_status: AtomicU16,
    /// What is asked for in `Retry-After` with such a refusal: seconds or a
    /// date. Empty (at start) for no such header.
    pub retry_after: Mutex<String>,
    /// How many more requests get something ([`Server::answer_only`]).
    left: Mutex<Option<usize>>,
    /// See [`Server::count_ended`].
    ended: tokio::sync::Mutex<Ended>,
    /// Transfers `max_conns` counts. A request is counted from the moment it
    /// is let in, so two that arrive together never both get the last place.
    admitted: AtomicUsize,
    /// Requests refused because of `max_conns`, [`Server::count_ended`] or
    /// [`Server::answer_only`].
    pub rejected: AtomicUsize,
    /// Every request received, in order, with its headers: lets a test
    /// assert which headers reached this server (cookies after a redirect,
    /// `If-Range`, a user agent). See [`State::requests_to`].
    pub request_log: Mutex<Vec<RequestRecord>>,
    /// Paths that answer `302 Found`, as `(path, Location)`. A redirect is
    /// answered whatever `valid_path` says. Add one with
    /// [`Server::redirect`].
    pub redirects: Mutex<Vec<(String, String)>>,
    /// Files besides the main one, each on its own path
    /// ([`Server::add_file`], [`Server::add_stream`]).
    files: Mutex<Vec<Arc<ExtraFile>>>,
    /// Paths that want a password, as `(path, the Authorization value they
    /// accept)` ([`Server::require_basic_auth`]).
    auth: Mutex<Vec<(String, String)>>,
    /// Paths that want a cookie, as `(path, name=value)`
    /// ([`Server::require_cookie`]).
    cookies: Mutex<Vec<(String, String)>>,
    /// Requests refused with 401 for a missing or wrong `Authorization`.
    pub unauthorized: AtomicUsize,
    /// A delay per 16 KiB for single paths, instead of `chunk_delay_ms`
    /// ([`Server::set_chunk_delay`]).
    delays: Mutex<Vec<(String, u64)>>,
    /// Extra response headers for single paths, as `(path, name, value)`
    /// ([`Server::set_header`]).
    headers: Mutex<Vec<(String, String, String)>>,
    /// Counters per path ([`State::active_on`] and its neighbours).
    paths: Mutex<HashMap<String, Arc<PathStats>>>,
    /// The main file's content after [`Server::replace_file`].
    replacement: Mutex<Option<Arc<Vec<u8>>>>,
    /// Goes up on [`Server::cut_connections`]; a transfer that started in an
    /// earlier epoch is cut.
    epoch: AtomicU64,
    /// Where transfers are held ([`Server::hold`]).
    gates: Mutex<Vec<Gate>>,
}

/// A file served besides the main one.
struct ExtraFile {
    path: String,
    body: Arc<Vec<u8>>,
    etag: String,
    /// Sent as a stream of unknown length: no `Content-Length`, no ranges,
    /// the end of the connection is the end of the file.
    stream: bool,
}

/// Holds transfers part-way until the test opens it: see [`Server::hold`].
/// Clones are the same gate. Dropping it does not open it.
#[derive(Clone)]
pub struct Gate {
    path: String,
    /// Only transfers that start at the first byte of the file.
    first_only: bool,
    after: u64,
    at: Arc<watch::Sender<AtGate>>,
}

#[derive(Default)]
struct AtGate {
    open: bool,
    held: usize,
}

impl Gate {
    /// Lets the transfers it holds go on, and all that come later. What the
    /// test changed before (an expired link, a cut) meets them first: they
    /// send nothing more under the old conditions.
    pub fn open(&self) {
        self.at.send_modify(|at| at.open = true);
    }

    /// Transfers it holds at this moment. One whose client has gone away is
    /// still held: the server notices when it writes again.
    pub fn held(&self) -> usize {
        self.at.borrow().held
    }

    /// Waits until it holds so many transfers, however long that takes. What
    /// they sent before is on its way to the client, which may not have read
    /// it yet.
    pub async fn holds(&self, transfers: usize) {
        let mut at = self.at.subscribe();
        let _ = at.wait_for(|at| at.held >= transfers).await;
    }

    /// Whether it stops a transfer on `path` that starts at byte `start`,
    /// has sent `sent` bytes, and would send `next` more.
    fn stops(&self, path: &str, start: usize, sent: usize, next: usize) -> bool {
        self.path == path
            && (start == 0 || !self.first_only)
            && (sent + next) as u64 > self.after
            && !self.at.borrow().open
    }

    async fn wait(&self) {
        let mut at = self.at.subscribe();
        self.at.send_modify(|at| at.held += 1);
        let _ = at.wait_for(|at| at.open).await;
        self.at.send_modify(|at| at.held -= 1);
    }
}

/// What one path has served.
#[derive(Default)]
struct PathStats {
    active: AtomicUsize,
    max_active: AtomicUsize,
    bytes_served: AtomicU64,
}

impl State {
    /// Whether a request is one more than [`Server::answer_only`] allows. If
    /// not, it is counted.
    fn is_used_up(&self) -> bool {
        match self.left.lock().unwrap().as_mut() {
            Some(0) => true,
            Some(left) => {
                *left -= 1;
                false
            }
            None => false,
        }
    }

    /// The logged requests for one path (including its query string).
    pub fn requests_to(&self, path: &str) -> Vec<RequestRecord> {
        let log = self.request_log.lock().unwrap();
        log.iter().filter(|r| r.path == path).cloned().collect()
    }

    /// Body transfers in flight on one path (including its query string):
    /// the connections a client holds open to that file right now. A
    /// connection the client closed leaves the count when the server next
    /// writes to it, so allow a chunk or two of delay.
    pub fn active_on(&self, path: &str) -> usize {
        self.stats(path).active.load(Ordering::SeqCst)
    }

    /// The most body transfers one path had in flight at once.
    pub fn max_active_on(&self, path: &str) -> usize {
        self.stats(path).max_active.load(Ordering::SeqCst)
    }

    /// Body bytes written to sockets for one path. The client may not have
    /// read all of them yet: a socket buffers.
    pub fn bytes_served_on(&self, path: &str) -> u64 {
        self.stats(path).bytes_served.load(Ordering::SeqCst)
    }

    /// A gate that stops this transfer before its next piece.
    fn gate(
        &self,
        path: &str,
        start: usize,
        sent: usize,
        next: usize,
        probe: bool,
    ) -> Option<Gate> {
        let gates = self.gates.lock().unwrap();
        gates
            .iter()
            .find(|gate| !probe && gate.stops(path, start, sent, next))
            .cloned()
    }

    fn stats(&self, path: &str) -> Arc<PathStats> {
        let mut paths = self.paths.lock().unwrap();
        paths.entry(path.to_owned()).or_default().clone()
    }

    /// The delay after each 16 KiB written on `path`, in milliseconds.
    fn delay_on(&self, path: &str) -> u64 {
        let delays = self.delays.lock().unwrap();
        delays
            .iter()
            .find(|(p, _)| p == path)
            .map_or_else(|| self.chunk_delay_ms.load(Ordering::SeqCst), |(_, ms)| *ms)
    }
}

/// One request as a test server received it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestRecord {
    /// `GET`, `POST`, ...
    pub method: String,
    /// Path and query, exactly as sent.
    pub path: String,
    /// Headers in the order received, names as sent.
    pub headers: Vec<(String, String)>,
    /// The request body (read when the request has a `Content-Length`).
    pub body: Vec<u8>,
}

impl RequestRecord {
    /// The first header with this name, ignoring case.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

/// A running file server: see [`serve`].
pub struct Server {
    /// The base URL, e.g. `http://127.0.0.1:1234`.
    pub base: String,
    pub state: Arc<State>,
    /// The main file's content (as served at start).
    pub body: Arc<Vec<u8>>,
}

impl Server {
    /// The main file's URL (its current `valid_path`).
    pub fn url(&self) -> Url {
        let path = self.state.valid_path.lock().unwrap().clone();
        Url::parse(&format!("{}{}", self.base, path)).unwrap()
    }

    /// Any path on this server.
    pub fn url_for(&self, path: &str) -> Url {
        Url::parse(&format!("{}{}", self.base, path)).unwrap()
    }

    /// Makes `path` answer `302 Found` with `Location: <to>` and returns the
    /// full URL of `path`. `to` may be a path on this server (`/file.bin`) or
    /// an absolute URL, such as another test server's [`Server::url`].
    pub fn redirect(&self, path: &str, to: &str) -> Url {
        let mut redirects = self.state.redirects.lock().unwrap();
        redirects.retain(|(from, _)| from != path);
        redirects.push((path.to_owned(), to.to_owned()));
        self.url_for(path)
    }

    /// Serves a second file on `path`, with its own length and ETag, and
    /// returns its content. Its bytes differ from the main file's at every
    /// offset ([`body_salted`] with salt 101). It is served whatever
    /// `valid_path` says and sends no `Last-Modified`; the other knobs
    /// (delays, drops, `max_conns`, `ranges`, `If-Range`) apply to it too.
    /// Adding the same path again replaces that file.
    pub fn add_file(&self, path: &str, len: usize, etag: &str) -> Arc<Vec<u8>> {
        self.add_body(path, body_salted(len, 101), etag)
    }

    /// Like [`Server::add_file`], with this content: a real video, or a
    /// playlist and its segments.
    pub fn add_body(&self, path: &str, body: Vec<u8>, etag: &str) -> Arc<Vec<u8>> {
        let body = Arc::new(body);
        let mut files = self.state.files.lock().unwrap();
        files.retain(|f| f.path != path);
        files.push(Arc::new(ExtraFile {
            path: path.to_owned(),
            body: body.clone(),
            etag: etag.to_owned(),
            stream: false,
        }));
        body
    }

    /// Stops serving a file that was added, as when a signed link runs out:
    /// its path answers 403 from now on. Transfers in flight are cut, those
    /// of the other files too.
    pub fn expire(&self, path: &str) {
        self.state.files.lock().unwrap().retain(|f| f.path != path);
        self.cut_connections();
    }

    /// Serves a file of unknown length on `path` and returns its content
    /// ([`body_salted`] with salt 157): every answer is a `200` without
    /// `Content-Length`, `ETag` or range support, and the body ends when the
    /// connection closes, the way live or generated content is sent. A
    /// client can only fetch it on one connection, from the start.
    pub fn add_stream(&self, path: &str, len: usize) -> Arc<Vec<u8>> {
        let body = Arc::new(body_salted(len, 157));
        let mut files = self.state.files.lock().unwrap();
        files.retain(|f| f.path != path);
        files.push(Arc::new(ExtraFile {
            path: path.to_owned(),
            body: body.clone(),
            etag: String::new(),
            stream: true,
        }));
        body
    }

    /// Protects `path` with HTTP Basic authentication: a request without
    /// `Authorization: Basic <user:password in base64>` gets `401` and no
    /// body. It applies to whatever the path serves (the main file, another
    /// file, a redirect) and returns the path's URL **without** the
    /// credentials, so a test decides itself where to put them.
    pub fn require_basic_auth(&self, path: &str, user: &str, password: &str) -> Url {
        let accepted = format!("Basic {}", base64(format!("{user}:{password}").as_bytes()));
        let mut auth = self.state.auth.lock().unwrap();
        auth.retain(|(p, _)| p != path);
        auth.push((path.to_owned(), accepted));
        self.url_for(path)
    }

    /// Refuses every request to `path` with `403` that does not have this
    /// cookie (`name=value`), whatever others it has.
    pub fn require_cookie(&self, path: &str, cookie: &str) {
        let mut cookies = self.state.cookies.lock().unwrap();
        cookies.push((path.to_owned(), cookie.to_owned()));
    }

    /// Throttles one path on its own: `delay` after each 16 KiB written on
    /// every connection to it, instead of `chunk_delay_ms`. With 16 KiB per
    /// 20 ms a connection carries about 0.8 MiB/s, so a file fetched on
    /// eight connections arrives eight times as fast as on one.
    pub fn set_chunk_delay(&self, path: &str, delay: Duration) {
        let mut delays = self.state.delays.lock().unwrap();
        delays.retain(|(p, _)| p != path);
        delays.push((path.to_owned(), delay.as_millis() as u64));
    }

    /// Adds a header to every answer of `path` that has a file in it or
    /// redirects, such as
    /// a `Content-Type`, or a `Content-Encoding` for a body that is packed.
    pub fn set_header(&self, path: &str, name: &str, value: &str) {
        let mut headers = self.state.headers.lock().unwrap();
        headers.push((path.to_owned(), name.to_owned(), value.to_owned()));
    }

    /// Holds every transfer on `path` before it has sent more than `after`
    /// bytes (it sends whole pieces of 16 KiB), until the test opens the
    /// [`Gate`]. For whatever a test does in the middle of a download: with a
    /// gate the download can't be over before, however slow the test is. The
    /// 1-byte probe is not held. Transfers can meet several gates; they go
    /// on when all of them are open.
    pub fn hold(&self, path: &str, after: u64) -> Gate {
        self.add_gate(path, after, false)
    }

    /// Like [`Server::hold`], for the transfers that start at the first byte
    /// of the file: one connection that is slower than the others.
    pub fn hold_first(&self, path: &str, after: u64) -> Gate {
        self.add_gate(path, after, true)
    }

    fn add_gate(&self, path: &str, after: u64, first_only: bool) -> Gate {
        let gate = Gate {
            path: path.to_owned(),
            first_only,
            after,
            at: Arc::default(),
        };
        self.state.gates.lock().unwrap().push(gate.clone());
        gate
    }

    /// Replaces the main file, as when a site publishes a new version on the
    /// same link: from now on its path serves `len` other bytes
    /// ([`body_salted`] with salt 53) under the new ETag. Transfers in flight
    /// are cut, so the client has to ask again and meets the new file.
    /// Returns the new content; [`Server::body`] stays the original.
    pub fn replace_file(&self, len: usize, etag: &str) -> Arc<Vec<u8>> {
        let body = Arc::new(body_salted(len, 53));
        *self.state.replacement.lock().unwrap() = Some(body.clone());
        *self.state.etag.lock().unwrap() = etag.to_owned();
        self.cut_connections();
        body
    }

    /// From now on the server allows a single connection and goes on counting
    /// one that is over until it has refused `refusals` others, with
    /// `cap_status`: like one that notices late that a client is gone. What it
    /// has sent so far counts as well. A request that comes while a file is
    /// being sent is looked at after that. 0 turns it off.
    pub async fn count_ended(&self, refusals: usize) {
        *self.state.ended.lock().await = Ended {
            refusals,
            owed: refusals,
        };
    }

    /// From now on only so many requests for a file get it, the 1-byte probe
    /// among them. Every one after that is refused with `cap_status` and
    /// `retry_after`, like by a server that counts requests and not
    /// connections. `None` takes that back.
    pub fn answer_only(&self, requests: impl Into<Option<usize>>) {
        *self.state.left.lock().unwrap() = requests.into();
    }

    /// Cuts every transfer in flight at its next 16 KiB chunk. Later requests
    /// are served normally. Use it after changing a knob such as `etag` or
    /// `last_modified`, to make the client reconnect and see the change.
    pub fn cut_connections(&self) {
        self.state.epoch.fetch_add(1, Ordering::SeqCst);
    }
}

/// Starts a file server on a free local port. It serves one file at
/// `/file.bin` (content from [`body`], ETag `"v1"`), honours `Range` and
/// `If-Range`, and answers other paths with 403 ([`State::expired_status`]).
pub async fn serve(config: ServerConfig) -> Server {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let body = Arc::new(body(config.len));
    let state = Arc::new(State::default());
    *state.etag.lock().unwrap() = "\"v1\"".into();
    *state.valid_path.lock().unwrap() = "/file.bin".into();
    state
        .chunk_delay_ms
        .store(config.chunk_delay.as_millis() as u64, Ordering::SeqCst);
    state.ranges.store(config.ranges, Ordering::SeqCst);
    state.cap_status.store(429, Ordering::SeqCst);
    state.expired_status.store(403, Ordering::SeqCst);
    let disposition = Arc::new(config.content_disposition);

    let (s, b) = (state.clone(), body.clone());
    tokio::spawn(async move {
        loop {
            let (socket, _) = listener.accept().await.unwrap();
            let (s, b, d) = (s.clone(), b.clone(), disposition.clone());
            tokio::spawn(async move {
                let _ = handle(socket, s, b, d).await;
            });
        }
    });
    Server { base, state, body }
}

/// Reads one request: the head, then as many body bytes as `Content-Length`
/// says.
async fn read_request(socket: &mut TcpStream) -> Option<RequestRecord> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 2048];
    let head_end = loop {
        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break i;
        }
        let n = socket.read(&mut chunk).await.ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&chunk[..n]);
    };
    let head = String::from_utf8_lossy(&buf[..head_end]).into_owned();
    let mut lines = head.split("\r\n");
    let mut first = lines.next()?.split(' ');
    let method = first.next()?.to_owned();
    let path = first.next()?.to_owned();
    let headers: Vec<(String, String)> = lines
        .filter_map(|l| l.split_once(':'))
        .map(|(k, v)| (k.trim().to_owned(), v.trim().to_owned()))
        .collect();

    let mut record = RequestRecord {
        method,
        path,
        headers,
        body: buf[head_end + 4..].to_vec(),
    };
    let want: usize = record
        .header("content-length")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    while record.body.len() < want {
        let n = socket.read(&mut chunk).await.ok()?;
        if n == 0 {
            break;
        }
        record.body.extend_from_slice(&chunk[..n]);
    }
    Some(record)
}

/// `bytes=a-b` or `bytes=a-` → inclusive (start, end), clamped to the body.
fn parse_range(value: &str, len: usize) -> Option<(usize, usize)> {
    let (a, b) = value.strip_prefix("bytes=")?.split_once('-')?;
    if len == 0 {
        return None;
    }
    let start: usize = a.parse().ok()?;
    let end: usize = if b.is_empty() {
        len - 1
    } else {
        b.parse().ok()?
    };
    (start < len && start <= end).then_some((start, end.min(len - 1)))
}

async fn handle(
    mut socket: TcpStream,
    state: Arc<State>,
    body: Arc<Vec<u8>>,
    disposition: Arc<Option<String>>,
) -> std::io::Result<()> {
    let Some(req) = read_request(&mut socket).await else {
        return Ok(());
    };
    state.requests.fetch_add(1, Ordering::SeqCst);
    state.request_log.lock().unwrap().push(req.clone());
    let range = req.header("range").map(str::to_owned);

    let accepted = {
        let auth = state.auth.lock().unwrap();
        auth.iter()
            .find(|(path, _)| *path == req.path)
            .map(|(_, accepted)| accepted.clone())
    };
    if accepted.is_some_and(|accepted| req.header("authorization") != Some(accepted.as_str())) {
        state.unauthorized.fetch_add(1, Ordering::SeqCst);
        let resp = "HTTP/1.1 401 Unauthorized\r\nWWW-Authenticate: Basic realm=\"test\"\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
        return socket.write_all(resp.as_bytes()).await;
    }
    let lacks_cookie = {
        let sent = req.header("cookie").unwrap_or_default();
        let has = |cookie: &str| sent.split("; ").any(|sent| sent == cookie);
        let cookies = state.cookies.lock().unwrap();
        cookies.iter().any(|(p, c)| *p == req.path && !has(c))
    };
    if lacks_cookie {
        let resp = "HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
        return socket.write_all(resp.as_bytes()).await;
    }

    let redirect = {
        let redirects = state.redirects.lock().unwrap();
        redirects
            .iter()
            .find(|(from, _)| *from == req.path)
            .map(|(_, to)| to.clone())
    };
    if let Some(to) = redirect {
        let mut resp = format!(
            "HTTP/1.1 302 Found\r\nLocation: {to}\r\nContent-Length: 0\r\nConnection: close\r\n"
        );
        for (_, name, value) in (state.headers.lock().unwrap().iter()).filter(|h| h.0 == req.path) {
            resp.push_str(&format!("{name}: {value}\r\n"));
        }
        resp.push_str("\r\n");
        return socket.write_all(resp.as_bytes()).await;
    }
    let extra = {
        let files = state.files.lock().unwrap();
        files.iter().find(|f| f.path == req.path).cloned()
    };
    let is_main = extra.is_none();
    let is_stream = extra.as_ref().is_some_and(|f| f.stream);
    if is_main && req.path != *state.valid_path.lock().unwrap() {
        return refuse(&mut socket, state.expired_status.load(Ordering::SeqCst)).await;
    }

    let (body, etag, last_modified) = match extra {
        Some(file) => (file.body.clone(), file.etag.clone(), String::new()),
        None => (
            state.replacement.lock().unwrap().clone().unwrap_or(body),
            state.etag.lock().unwrap().clone(),
            state.last_modified.lock().unwrap().clone(),
        ),
    };
    let epoch = state.epoch.load(Ordering::SeqCst);
    let len = body.len();
    let mut ranged = state.ranges.load(Ordering::SeqCst) && range.is_some() && !is_stream;
    let cap = state.max_conns.load(Ordering::SeqCst);
    let is_probe = range.as_deref() == Some("bytes=0-0");
    let limit = if ranged && !is_probe && cap > 0 {
        cap
    } else {
        usize::MAX
    };
    if state.is_used_up() {
        return turn_away(&mut socket, &state).await;
    }
    let mut ended = state.ended.lock().await;
    if ended.owed > 0 {
        ended.owed -= 1;
        drop(ended);
        return turn_away(&mut socket, &state).await;
    }
    ended.owed = ended.refusals;
    // Held until the transfer is over too, so that the next request is looked
    // at after it.
    let _turn = (ended.refusals > 0).then_some(ended);
    // Held until the transfer is over, however it ends.
    let Some(_place) = Place::take(&state, limit) else {
        return turn_away(&mut socket, &state).await;
    };
    if ranged {
        state.range_requests.fetch_add(1, Ordering::SeqCst);
        let range = range.clone().unwrap_or_default();
        state.range_log.lock().unwrap().push(range);
        // `If-Range` names the version the client has pieces of. If ours is
        // another one, the range is ignored and the whole file is sent.
        let stale = req
            .header("if-range")
            .is_some_and(|v| v != etag && v != last_modified);
        if stale && !state.ignore_if_range.load(Ordering::SeqCst) {
            ranged = false;
        }
    }
    let (status, start, end) = if ranged {
        match parse_range(&range.unwrap_or_default(), len) {
            Some((s, e)) => ("206 Partial Content", s, e),
            None => {
                let resp = format!(
                    "HTTP/1.1 416 Range Not Satisfiable\r\nContent-Range: bytes */{len}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                );
                return socket.write_all(resp.as_bytes()).await;
            }
        }
    } else {
        ("200 OK", 0, len.saturating_sub(1))
    };
    let slice: &[u8] = if len == 0 { &[] } else { &body[start..=end] };
    let header_delay = state.header_delay_ms.load(Ordering::SeqCst);
    if header_delay > 0 && slice.len() > 1 {
        tokio::time::sleep(Duration::from_millis(header_delay)).await;
    }

    let mut head = format!("HTTP/1.1 {status}\r\nConnection: close\r\n");
    let total = match state.announced_len.load(Ordering::SeqCst) {
        announced if is_main && announced > 0 => announced,
        _ => len as u64,
    };
    if !is_stream {
        let length = if ranged { slice.len() as u64 } else { total };
        head.push_str(&format!("Content-Length: {length}\r\n"));
    }
    if !etag.is_empty() {
        head.push_str(&format!("ETag: {etag}\r\n"));
    }
    if !last_modified.is_empty() {
        head.push_str(&format!("Last-Modified: {last_modified}\r\n"));
    }
    if ranged {
        head.push_str(&format!(
            "Content-Range: bytes {start}-{end}/{total}\r\nAccept-Ranges: bytes\r\n"
        ));
    }
    if let Some(d) = disposition.as_ref().as_ref().filter(|_| is_main) {
        head.push_str(&format!("Content-Disposition: {d}\r\n"));
    }
    for (_, name, value) in (state.headers.lock().unwrap().iter()).filter(|h| h.0 == req.path) {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    head.push_str("\r\n");
    socket.write_all(head.as_bytes()).await?;

    let now = state.active.fetch_add(1, Ordering::SeqCst) + 1;
    state.max_active.fetch_max(now, Ordering::SeqCst);
    let stats = state.stats(&req.path);
    let now = stats.active.fetch_add(1, Ordering::SeqCst) + 1;
    stats.max_active.fetch_max(now, Ordering::SeqCst);
    let slow = ranged && start == 0 && slice.len() > 1;
    let transfer = Transfer {
        path: &req.path,
        stats: &stats,
        // Only the main file's link can expire.
        expires_with: is_main.then_some(req.path.as_str()),
        epoch,
        ranged,
        slow,
        start,
        is_probe: ranged && is_probe,
    };
    let result = stream_body(&mut socket, &state, slice, transfer).await;
    state.active.fetch_sub(1, Ordering::SeqCst);
    stats.active.fetch_sub(1, Ordering::SeqCst);
    result
}

/// Answers with a status and no body.
async fn refuse(socket: &mut TcpStream, status: u16) -> std::io::Result<()> {
    refuse_with(socket, status, "").await
}

async fn refuse_with(socket: &mut TcpStream, status: u16, headers: &str) -> std::io::Result<()> {
    let resp = format!(
        "HTTP/1.1 {status} {}\r\n{headers}Content-Length: 0\r\nConnection: close\r\n\r\n",
        reason(status)
    );
    socket.write_all(resp.as_bytes()).await
}

/// Refuses a request that is one too many.
async fn turn_away(socket: &mut TcpStream, state: &State) -> std::io::Result<()> {
    state.rejected.fetch_add(1, Ordering::SeqCst);
    let wait = state.retry_after.lock().unwrap().clone();
    let wait = match wait.as_str() {
        "" => String::new(),
        wait => format!("Retry-After: {wait}\r\n"),
    };
    refuse_with(socket, state.cap_status.load(Ordering::SeqCst), &wait).await
}

/// What a server that notices late that a client is gone has still to refuse.
#[derive(Default)]
struct Ended {
    /// How many requests each one costs that was answered.
    refusals: usize,
    /// How many are left of that.
    owed: usize,
}

/// One of the transfers a server with `max_conns` allows at once.
struct Place(Arc<State>);

impl Place {
    /// `None` if `limit` places are taken.
    fn take(state: &Arc<State>, limit: usize) -> Option<Self> {
        let taken = &state.admitted;
        let mut n = taken.load(Ordering::SeqCst);
        while n < limit {
            match taken.compare_exchange(n, n + 1, Ordering::SeqCst, Ordering::SeqCst) {
                Ok(_) => return Some(Self(state.clone())),
                Err(actual) => n = actual,
            }
        }
        None
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        self.0.admitted.fetch_sub(1, Ordering::SeqCst);
    }
}

/// What `stream_body` needs to know about the response it is sending.
struct Transfer<'a> {
    /// The path that was asked for.
    path: &'a str,
    /// That path's counters.
    stats: &'a PathStats,
    /// The path this transfer dies with, once it is no longer `valid_path`.
    expires_with: Option<&'a str>,
    /// The server's epoch when the transfer started.
    epoch: u64,
    ranged: bool,
    slow: bool,
    /// The offset in the file of the first byte sent.
    start: usize,
    is_probe: bool,
}

async fn stream_body(
    socket: &mut TcpStream,
    state: &State,
    slice: &[u8],
    transfer: Transfer<'_>,
) -> std::io::Result<()> {
    let Transfer {
        path,
        stats,
        expires_with,
        epoch,
        ranged,
        slow,
        start,
        is_probe,
    } = transfer;
    let cut_at = if ranged && take_one(&state.drops_left) {
        Some(state.drop_after.load(Ordering::SeqCst))
    } else {
        None
    };

    let mut sent = 0;
    for piece in slice.chunks(16 * 1024) {
        // Before the looks at what has changed: that is what a test does
        // while it holds a transfer.
        while let Some(gate) = state.gate(path, start, sent, piece.len(), is_probe) {
            gate.wait().await;
        }
        if expires_with.is_some_and(|path| *state.valid_path.lock().unwrap() != path)
            && !state.expired_run_on.load(Ordering::SeqCst)
        {
            return Ok(()); // link "expired": cut the connection
        }
        if state.epoch.load(Ordering::SeqCst) != epoch {
            return Ok(()); // the test asked for open transfers to be cut
        }
        let piece = match cut_at {
            Some(cut) if sent + piece.len() > cut => {
                let keep = cut.saturating_sub(sent);
                socket.write_all(&piece[..keep]).await?;
                state.bytes_served.fetch_add(keep as u64, Ordering::SeqCst);
                stats.bytes_served.fetch_add(keep as u64, Ordering::SeqCst);
                return Ok(()); // drop mid-body
            }
            _ => piece,
        };
        socket.write_all(piece).await?;
        sent += piece.len();
        state
            .bytes_served
            .fetch_add(piece.len() as u64, Ordering::SeqCst);
        stats
            .bytes_served
            .fetch_add(piece.len() as u64, Ordering::SeqCst);
        let mut delay = state.delay_on(path);
        if slow {
            delay += state.slow_first_ms.load(Ordering::SeqCst);
        }
        if delay > 0 {
            tokio::time::sleep(Duration::from_millis(delay)).await;
        }
    }
    socket.flush().await
}

/// Standard base64 with padding, for the `Authorization` value a protected
/// path accepts.
fn base64(input: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for group in input.chunks(3) {
        let n = group
            .iter()
            .enumerate()
            .fold(0u32, |n, (i, &b)| n | u32::from(b) << (16 - 8 * i));
        for i in 0..4 {
            if i <= group.len() {
                out.push(ALPHABET[(n >> (18 - 6 * i)) as usize & 63] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// Decrements `n` if it's above zero. Returns whether it did.
fn take_one(n: &AtomicUsize) -> bool {
    let mut cur = n.load(Ordering::SeqCst);
    while cur > 0 {
        match n.compare_exchange(cur, cur - 1, Ordering::SeqCst, Ordering::SeqCst) {
            Ok(_) => return true,
            Err(actual) => cur = actual,
        }
    }
    false
}

/// One fixed response for [`serve_pages`].
pub struct Page {
    pub path: String,
    pub content_type: String,
    pub body: Vec<u8>,
    /// The status code; 200 unless changed with [`Page::with_status`].
    pub status: u16,
    /// Extra response headers, sent as given ([`Page::with_header`]).
    pub headers: Vec<(String, String)>,
}

impl Page {
    /// A `200` page with this body.
    pub fn new(path: &str, content_type: &str, body: impl Into<Vec<u8>>) -> Self {
        Self {
            path: path.into(),
            content_type: content_type.into(),
            body: body.into(),
            status: 200,
            headers: Vec::new(),
        }
    }

    /// Answers with another status, e.g. 404 with a JSON error body, or 429.
    pub fn with_status(mut self, status: u16) -> Self {
        self.status = status;
        self
    }

    /// Adds a response header, e.g. `Set-Cookie` or `Retry-After`. May be
    /// called several times, also with the same name.
    pub fn with_header(mut self, name: &str, value: &str) -> Self {
        self.headers.push((name.into(), value.into()));
        self
    }

    /// A `302` from `path` to `location` (a path on the same server or an
    /// absolute URL).
    pub fn redirect(path: &str, location: &str) -> Self {
        Self::new(path, "text/plain", "")
            .with_status(302)
            .with_header("Location", location)
    }
}

/// The reason phrase for a status line. Clients ignore it; it is here so the
/// responses read well in a packet dump.
fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        204 => "No Content",
        205 => "Reset Content",
        206 => "Partial Content",
        301 => "Moved Permanently",
        302 => "Found",
        303 => "See Other",
        307 => "Temporary Redirect",
        308 => "Permanent Redirect",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        410 => "Gone",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        503 => "Service Unavailable",
        _ => "Status",
    }
}

/// A running pages server: see [`serve_pages_logged`].
pub struct PageServer {
    /// The base URL, e.g. `http://127.0.0.1:1234`.
    pub base: String,
    /// Every request received, in order, found or not.
    pub request_log: Arc<Mutex<Vec<RequestRecord>>>,
}

impl PageServer {
    /// The logged requests for one path (including its query string).
    pub fn requests_to(&self, path: &str) -> Vec<RequestRecord> {
        let log = self.request_log.lock().unwrap();
        log.iter().filter(|r| r.path == path).cloned().collect()
    }
}

/// Serves fixed pages by path (no ranges); anything else is 404. For tests
/// of code that reads pages and APIs, such as extractors. Returns the base
/// URL, e.g. `http://127.0.0.1:1234`.
///
/// The path is matched exactly, query string included, whatever the method.
/// A page answers 200 unless it was given another status
/// ([`Page::with_status`]), and may carry extra headers
/// ([`Page::with_header`]).
pub async fn serve_pages(pages: Vec<Page>) -> String {
    serve_pages_logged(pages).await.base
}

/// [`serve_pages`], also recording every request (method, path, headers and
/// body), for tests that assert what a client sent.
pub async fn serve_pages_logged(pages: Vec<Page>) -> PageServer {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let pages = Arc::new(pages);
    let request_log = Arc::new(Mutex::new(Vec::new()));
    let log = request_log.clone();
    tokio::spawn(async move {
        loop {
            let (mut socket, _) = listener.accept().await.unwrap();
            let (pages, log) = (pages.clone(), log.clone());
            tokio::spawn(async move {
                let Some(req) = read_request(&mut socket).await else {
                    return;
                };
                let found = pages.iter().find(|p| p.path == req.path);
                log.lock().unwrap().push(req);
                let Some(page) = found else {
                    let head =
                        "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                    let _ = socket.write_all(head.as_bytes()).await;
                    return;
                };
                let mut head = format!(
                    "HTTP/1.1 {} {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\n",
                    page.status,
                    reason(page.status),
                    page.content_type,
                    page.body.len()
                );
                for (name, value) in &page.headers {
                    head.push_str(&format!("{name}: {value}\r\n"));
                }
                head.push_str("\r\n");
                let _ = socket.write_all(head.as_bytes()).await;
                let _ = socket.write_all(&page.body).await;
            });
        }
    });
    PageServer { base, request_log }
}
