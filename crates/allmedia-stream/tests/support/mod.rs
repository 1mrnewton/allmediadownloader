//! A small scripted HTTP/1.1 server for the tests, and made-up stream
//! content to serve from it.
//!
//! The server binds to 127.0.0.1 on a port chosen at run time. A test hands
//! it one function from request to reply; the server records every request
//! and counts how many it is answering at the same moment.

// Each test file uses a part of this module.
#![allow(
    dead_code,
    unreachable_pub,
    missing_debug_implementations,
    clippy::unwrap_used
)]

use std::{
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use allmedia_net::{Net, NetConfig, RetryPolicy};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::Notify,
    task::JoinHandle,
};
use url::Url;

/// One request the server received.
#[derive(Debug, Clone)]
pub struct Request {
    /// The path with its query string, as sent: `/v/seg-3.ts?token=1`.
    pub target: String,
    /// Header names in lower case, and their values.
    pub headers: Vec<(String, String)>,
    /// How many requests for the same target came before this one.
    pub nth: usize,
}

impl Request {
    /// The path without the query string.
    pub fn path(&self) -> &str {
        self.target.split('?').next().unwrap_or(&self.target)
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(sent, _)| sent == name)
            .map(|(_, value)| value.as_str())
    }

    /// The first and last byte of `Range: bytes=first-last`.
    pub fn range(&self) -> Option<(usize, usize)> {
        let range = self.header("range")?.strip_prefix("bytes=")?;
        let (first, last) = range.split_once('-')?;
        Some((first.parse().ok()?, last.parse().ok()?))
    }
}

/// What the server answers.
#[derive(Debug, Clone)]
pub struct Reply {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    /// Waited before the first byte of the answer is written.
    pub delay: Duration,
    /// The `Content-Length` to send: the body's own when `Auto`.
    pub length: Length,
    /// Close the connection after this many body bytes.
    pub cut_at: Option<usize>,
    /// Waited after the last byte of the answer, before the connection is
    /// closed.
    pub linger: Duration,
    /// Waited for before the first byte.
    pub gate: Option<Arc<Notify>>,
}

/// What `Content-Length` says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Length {
    /// The real length of the body.
    Auto,
    /// No header: the body ends when the connection closes.
    Unsaid,
    /// This number, true or not.
    Claimed(usize),
}

impl Reply {
    pub fn ok(body: impl Into<Vec<u8>>) -> Self {
        Self {
            status: 200,
            headers: Vec::new(),
            body: body.into(),
            delay: Duration::ZERO,
            length: Length::Auto,
            cut_at: None,
            linger: Duration::ZERO,
            gate: None,
        }
    }

    pub fn status(status: u16) -> Self {
        Self {
            status,
            ..Self::ok(Vec::new())
        }
    }

    pub fn redirect(to: &str) -> Self {
        Self::status(302).header("Location", to)
    }

    /// `file` as a server with range support serves it: the whole of it, or
    /// the part a `Range` header asks for as a 206.
    pub fn file(request: &Request, file: &[u8]) -> Self {
        match request.range() {
            Some((first, last)) if first < file.len() => {
                let last = last.min(file.len() - 1);
                Self {
                    status: 206,
                    ..Self::ok(&file[first..=last])
                }
                .header(
                    "Content-Range",
                    &format!("bytes {first}-{last}/{}", file.len()),
                )
            }
            Some(_) => Self::status(416),
            None => Self::ok(file),
        }
    }

    pub fn header(mut self, name: &str, value: &str) -> Self {
        self.headers.push((name.to_owned(), value.to_owned()));
        self
    }

    pub fn delay(mut self, delay: Duration) -> Self {
        self.delay = delay;
        self
    }

    pub fn length(mut self, length: Length) -> Self {
        self.length = length;
        self
    }

    /// Holds the answer back until `gate` is notified.
    pub fn after(mut self, gate: &Arc<Notify>) -> Self {
        self.gate = Some(Arc::clone(gate));
        self
    }

    pub fn linger(mut self, linger: Duration) -> Self {
        self.linger = linger;
        self
    }

    pub fn cut_at(mut self, bytes: usize) -> Self {
        self.cut_at = Some(bytes);
        self
    }
}

#[derive(Default)]
struct Shared {
    log: Mutex<Vec<Request>>,
    active: AtomicUsize,
    max_active: AtomicUsize,
}

/// A running server. It stops when this is dropped.
pub struct Server {
    pub base: Url,
    shared: Arc<Shared>,
    task: JoinHandle<()>,
}

impl Server {
    /// Starts a server that answers every request with what `handler`
    /// returns for it.
    pub async fn start(handler: impl Fn(&Request) -> Reply + Send + Sync + 'static) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let shared = Arc::new(Shared::default());
        let handler = Arc::new(handler);
        let task = tokio::spawn({
            let shared = Arc::clone(&shared);
            async move {
                loop {
                    let Ok((socket, _)) = listener.accept().await else {
                        return;
                    };
                    let shared = Arc::clone(&shared);
                    let handler = Arc::clone(&handler);
                    tokio::spawn(async move {
                        let _ = answer(socket, &shared, handler.as_ref()).await;
                    });
                }
            }
        });
        Self {
            base: Url::parse(&format!("http://{address}/")).unwrap(),
            shared,
            task,
        }
    }

    /// The link to `path` on this server.
    pub fn url(&self, path: &str) -> Url {
        self.base.join(path).unwrap()
    }

    /// Every request so far, in the order received.
    pub fn requests(&self) -> Vec<Request> {
        self.shared.log.lock().unwrap().clone()
    }

    /// The targets of every request so far, in the order received.
    pub fn targets(&self) -> Vec<String> {
        self.requests()
            .into_iter()
            .map(|request| request.target)
            .collect()
    }

    /// How many requests came for `target`.
    pub fn hits(&self, target: &str) -> usize {
        self.requests()
            .iter()
            .filter(|request| request.target == target)
            .count()
    }

    /// The most requests that were being answered at the same moment.
    pub fn max_active(&self) -> usize {
        self.shared.max_active.load(Ordering::SeqCst)
    }

    /// Forgets the requests so far, so a test can look at what comes next.
    pub fn forget(&self) {
        self.shared.log.lock().unwrap().clear();
        self.shared.max_active.store(0, Ordering::SeqCst);
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Reads one request, answers it and closes the connection.
async fn answer(
    mut socket: TcpStream,
    shared: &Shared,
    handler: &(dyn Fn(&Request) -> Reply + Send + Sync),
) -> std::io::Result<()> {
    let mut head = Vec::new();
    let mut buffer = [0u8; 4096];
    while !head.windows(4).any(|window| window == b"\r\n\r\n") {
        let read = socket.read(&mut buffer).await?;
        if read == 0 || head.len() > 64 * 1024 {
            return Ok(());
        }
        head.extend_from_slice(&buffer[..read]);
    }
    let head = String::from_utf8_lossy(&head).into_owned();
    let mut lines = head.split("\r\n");
    let target = lines
        .next()
        .and_then(|line| line.split(' ').nth(1))
        .unwrap_or("/")
        .to_owned();
    let headers = lines
        .filter_map(|line| line.split_once(':'))
        .map(|(name, value)| (name.trim().to_ascii_lowercase(), value.trim().to_owned()))
        .collect();

    let request = {
        let mut log = shared.log.lock().unwrap();
        let nth = log
            .iter()
            .filter(|earlier| earlier.target == target)
            .count();
        let request = Request {
            target,
            headers,
            nth,
        };
        log.push(request.clone());
        request
    };

    let active = shared.active.fetch_add(1, Ordering::SeqCst) + 1;
    shared.max_active.fetch_max(active, Ordering::SeqCst);
    let reply = handler(&request);
    let answering = Answering(&shared.active);
    write(&mut socket, &reply, answering).await?;
    socket.shutdown().await
}

/// One request that is being answered, until this is dropped.
struct Answering<'a>(&'a AtomicUsize);

impl Drop for Answering<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

async fn write(
    socket: &mut TcpStream,
    reply: &Reply,
    answering: Answering<'_>,
) -> std::io::Result<()> {
    tokio::time::sleep(reply.delay).await;
    if let Some(gate) = &reply.gate {
        gate.notified().await;
    }
    let reason = match reply.status {
        200 => "OK",
        206 => "Partial Content",
        302 => "Found",
        403 => "Forbidden",
        404 => "Not Found",
        410 => "Gone",
        416 => "Range Not Satisfiable",
        500 => "Internal Server Error",
        _ => "Status",
    };
    let mut head = format!(
        "HTTP/1.1 {} {reason}\r\nConnection: close\r\n",
        reply.status
    );
    match reply.length {
        Length::Auto => head.push_str(&format!("Content-Length: {}\r\n", reply.body.len())),
        Length::Claimed(length) => head.push_str(&format!("Content-Length: {length}\r\n")),
        Length::Unsaid => {}
    }
    for (name, value) in &reply.headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    head.push_str("\r\n");
    socket.write_all(head.as_bytes()).await?;
    let body = match reply.cut_at {
        Some(bytes) => &reply.body[..bytes.min(reply.body.len())],
        None => &reply.body,
    };
    // The client may ask for more the moment it has the last byte, and this
    // answer is no longer open then. One that breaks off is open for longer.
    let (body, last) = body.split_at(body.len().saturating_sub(1));
    socket.write_all(body).await?;
    if reply.cut_at.is_none() {
        drop(answering);
    }
    socket.write_all(last).await?;
    socket.flush().await?;
    tokio::time::sleep(reply.linger).await;
    Ok(())
}

/// A client that gives up at once instead of retrying by itself, so a test
/// sees exactly the requests the fetch decides to make.
pub fn net() -> Net {
    Net::new(&NetConfig {
        retry: RetryPolicy::NONE,
        ..NetConfig::default()
    })
    .unwrap()
}

/// A client with the waits and repeats the apps have.
pub fn patient_net() -> Net {
    Net::new(&NetConfig {
        // No test ends because a server that is held says nothing.
        read_timeout: Duration::from_secs(60 * 60),
        ..NetConfig::default()
    })
    .unwrap()
}

/// How often that client sends a request that is turned away.
pub const ATTEMPTS: usize = 4;

/// Waits for something that has to happen, in a test whose clock is stopped:
/// it goes on by a few milliseconds whenever nobody has anything to do.
pub async fn soon<T>(what: &str, future: impl Future<Output = T>) -> T {
    let mut future = std::pin::pin!(future);
    // Twenty minutes of that clock, and only for a test that hangs.
    for _ in 0..240_000 {
        let tick = Duration::from_millis(5);
        if let Ok(value) = tokio::time::timeout(tick, &mut future).await {
            return value;
        }
    }
    panic!("never happened: {what}");
}

/// A server that turns a request away and asks for `wait` in `Retry-After`.
pub fn turned_away(status: u16, wait: Option<&str>) -> Reply {
    let reply = Reply::status(status);
    match wait {
        Some(wait) => reply.header("Retry-After", wait),
        None => reply,
    }
}

/// A folder of the test's own under `target/`, empty.
pub fn folder(name: &str) -> std::path::PathBuf {
    let folder = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/allmedia-stream-tests")
        .join(format!("{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&folder);
    std::fs::create_dir_all(&folder).unwrap();
    folder
}

/// Made-up bytes that differ from one `seed` to the next.
pub fn bytes(seed: usize, length: usize) -> Vec<u8> {
    (0..length)
        .map(|index| ((index * 31 + seed * 89 + 7) % 251) as u8)
        .collect()
}

/// A made-up MPEG-TS segment: `packets` packets of 188 bytes, each starting
/// with the sync byte.
pub fn ts_segment(seed: usize, packets: usize) -> Vec<u8> {
    let mut segment = bytes(seed, packets * 188);
    for packet in segment.chunks_mut(188) {
        packet[0] = 0x47;
    }
    segment
}

/// A made-up MP4 box: its size, its four-letter type, then filler.
pub fn mp4_box(kind: &[u8; 4], seed: usize, length: usize) -> Vec<u8> {
    let mut data = bytes(seed, length.max(8));
    let size = data.len() as u32;
    data[..4].copy_from_slice(&size.to_be_bytes());
    data[4..8].copy_from_slice(kind);
    data
}

/// A complete MPEG-TS stream: a media playlist of whole-file segments
/// `seg-0.ts`, `seg-1.ts`, ... beside it.
pub struct Vod {
    pub playlist: String,
    pub segments: Vec<Vec<u8>>,
}

impl Vod {
    /// `count` segments of different sizes, each four seconds long.
    pub fn ts(count: usize) -> Self {
        let segments: Vec<Vec<u8>> = (0..count)
            .map(|index| ts_segment(index, 3 + index % 5))
            .collect();
        let mut playlist = String::from(
            "#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-TARGETDURATION:4\n#EXT-X-PLAYLIST-TYPE:VOD\n",
        );
        for index in 0..count {
            playlist.push_str(&format!("#EXTINF:4.0,\nseg-{index}.ts\n"));
        }
        playlist.push_str("#EXT-X-ENDLIST\n");
        Self { playlist, segments }
    }

    /// The segment a path such as `/v/seg-12.ts` names.
    pub fn segment(&self, path: &str) -> Option<(usize, &[u8])> {
        let name = path.rsplit('/').next()?;
        let index: usize = name
            .strip_prefix("seg-")?
            .strip_suffix(".ts")?
            .parse()
            .ok()?;
        Some((index, self.segments.get(index)?.as_slice()))
    }

    /// Answers `index.m3u8` with the playlist and `seg-N.ts` with a segment,
    /// wherever they are; anything else with 404.
    pub fn reply(&self, request: &Request) -> Reply {
        if request.path().ends_with("/index.m3u8") {
            return playlist(&self.playlist);
        }
        match self.segment(request.path()) {
            Some((_, segment)) => Reply::file(request, segment),
            None => Reply::status(404),
        }
    }
}

/// A playlist as a server sends it.
pub fn playlist(text: &str) -> Reply {
    Reply::ok(text.as_bytes()).header("Content-Type", "application/vnd.apple.mpegurl")
}

/// The index of the segment a target such as `/v/seg-12.ts?x=1` names.
pub fn segment_index(target: &str) -> Option<usize> {
    let path = target.split('?').next()?;
    let name = path.rsplit('/').next()?;
    let number = name.strip_prefix("seg-")?;
    number.split('.').next()?.parse().ok()
}
