//! A file server that answers in ways HTTP doesn't foresee, each of them seen
//! on a real one. `allmedia-testkit` has the ordinary server.

use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use allmedia_net::Url;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::watch,
};

/// As [`Manners::cap_status`]: no answer at all, the connection is reset.
pub(crate) const HANGS_UP: u16 = 0;

/// What a server says about the version of its file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Etag {
    /// The same with every reply, as it should be.
    Fixed(&'static str),
    /// Another one with every reply.
    PerReply,
}

/// What a server does with a range request that has an `If-Range`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum IfRange {
    /// `206` if the ETag is the file's, otherwise `200`.
    Honoured,
    /// `200` and the whole file, whatever the ETag: GitLab's release files,
    /// once the site's cache holds them.
    WholeFile,
    /// `206`, whatever the ETag.
    Ignored,
}

/// How the server behaves. All of it can be changed while it runs
/// ([`Odd::change`]).
#[derive(Debug, Clone)]
pub(crate) struct Manners {
    /// What the bytes of the file are made from: another number, another
    /// file.
    pub(crate) version: usize,
    pub(crate) etag: Etag,
    pub(crate) last_modified: Option<&'static str>,
    pub(crate) if_range: IfRange,
    /// Off: every answer is a `200`.
    pub(crate) ranges: bool,
    /// The only path that leads to the file. Others get `dead_status`.
    /// Transfers that run already go on to their end.
    pub(crate) alive: &'static str,
    pub(crate) dead_status: u16,
    /// Connections allowed at once, the probe included. 0: any number.
    pub(crate) cap: usize,
    pub(crate) cap_status: u16,
    /// Resets every so many-th connection for a range, whatever the cap: what
    /// a bad line does by chance. 0: none.
    pub(crate) resets_every: usize,
    /// How long a connection is still counted after it was closed.
    pub(crate) linger: Duration,
    /// Delay after each 16 KiB.
    pub(crate) chunk_delay: Duration,
    /// The same on top, for transfers that start before `slow_before`.
    pub(crate) slow_delay: Duration,
    pub(crate) slow_before: usize,
    /// Bodies are cut after so many bytes. 0: never.
    pub(crate) cut_after: usize,
    /// Bodies stop once so many bytes are sent, also where they end or are
    /// cut, until a change lets them go on: whatever a test does in the
    /// middle of a download, the download can't be over before. It counts
    /// whole pieces of 16 KiB. `usize::MAX`: never.
    pub(crate) held_at: usize,
    /// So many requests are answered. The others are read and left open.
    pub(crate) answers: usize,
}

impl Default for Manners {
    fn default() -> Self {
        Self {
            version: 0,
            etag: Etag::Fixed("\"v1\""),
            last_modified: None,
            if_range: IfRange::Honoured,
            ranges: true,
            alive: "/file.bin",
            dead_status: 403,
            cap: 0,
            cap_status: 403,
            resets_every: 0,
            linger: Duration::ZERO,
            chunk_delay: Duration::ZERO,
            slow_delay: Duration::ZERO,
            slow_before: 1,
            cut_after: 0,
            held_at: usize::MAX,
            answers: usize::MAX,
        }
    }
}

/// One request, in the order of arrival.
#[derive(Debug, Clone)]
pub(crate) struct Asked {
    pub(crate) at: Instant,
    pub(crate) path: String,
    pub(crate) range: Option<String>,
    pub(crate) if_range: Option<String>,
    /// The status of the answer, or of the one it would have got.
    pub(crate) status: u16,
}

pub(crate) struct Odd {
    base: String,
    state: Arc<State>,
}

struct State {
    len: usize,
    manners: watch::Sender<Manners>,
    log: Mutex<Vec<Asked>>,
    /// The file, by version.
    bodies: Mutex<HashMap<usize, Arc<Vec<u8>>>>,
    /// The transfers that run now, by path.
    transfers: Mutex<HashMap<String, usize>>,
    replies: AtomicUsize,
    /// Bytes of bodies.
    sent: AtomicUsize,
    /// Requests for a part of the file.
    parts: AtomicUsize,
    /// Connections that count for the cap.
    counted: AtomicUsize,
}

/// The file of so many bytes. Every version differs at every offset.
pub(crate) fn content(version: usize, len: usize) -> Vec<u8> {
    (0..len)
        .map(|i| ((i * 31 + 7 + version) % 251) as u8)
        .collect()
}

impl Odd {
    pub(crate) async fn serve(len: usize, manners: Manners) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let state = Arc::new(State {
            len,
            manners: watch::Sender::new(manners),
            log: Mutex::default(),
            bodies: Mutex::default(),
            transfers: Mutex::default(),
            replies: AtomicUsize::new(0),
            sent: AtomicUsize::new(0),
            parts: AtomicUsize::new(0),
            counted: AtomicUsize::new(0),
        });
        let serving = state.clone();
        tokio::spawn(async move {
            loop {
                let (socket, _) = listener.accept().await.unwrap();
                let state = serving.clone();
                tokio::spawn(async move {
                    // The client may be gone at any point.
                    let _ = handle(socket, &state).await;
                });
            }
        });
        Self { base, state }
    }

    pub(crate) fn url(&self, path: &str) -> Url {
        Url::parse(&format!("{}{path}", self.base)).unwrap()
    }

    pub(crate) fn change(&self, change: impl FnOnce(&mut Manners)) {
        self.state.manners.send_modify(change);
    }

    pub(crate) fn log(&self) -> Vec<Asked> {
        self.state.log.lock().unwrap().clone()
    }

    /// The transfers that run on this path. One the other side has closed
    /// counts until its next chunk.
    pub(crate) fn running(&self, path: &str) -> usize {
        let transfers = self.state.transfers.lock().unwrap();
        transfers.get(path).copied().unwrap_or_default()
    }

    /// The bytes of the file sent so far, also those the download has not
    /// written yet: that takes a while when the disk is busy.
    pub(crate) fn sent(&self) -> usize {
        self.state.sent.load(Ordering::SeqCst)
    }

    /// The file as it is served now.
    pub(crate) fn content(&self) -> Vec<u8> {
        content(self.state.manners.borrow().version, self.state.len)
    }
}

/// A connection that counts for the cap, until some time after it ended.
struct Counted {
    state: Arc<State>,
    /// One that is turned away is not counted on.
    was_let_in: bool,
}

impl Drop for Counted {
    fn drop(&mut self) {
        let state = self.state.clone();
        let linger = state.manners.borrow().linger;
        if linger.is_zero() || !self.was_let_in {
            state.counted.fetch_sub(1, Ordering::SeqCst);
            return;
        }
        tokio::spawn(async move {
            tokio::time::sleep(linger).await;
            state.counted.fetch_sub(1, Ordering::SeqCst);
        });
    }
}

/// A transfer that runs.
struct Transfer<'a>(&'a State, String);

impl<'a> Transfer<'a> {
    fn start(state: &'a State, path: String) -> Self {
        let mut transfers = state.transfers.lock().unwrap();
        *transfers.entry(path.clone()).or_default() += 1;
        Self(state, path)
    }
}

impl Drop for Transfer<'_> {
    fn drop(&mut self) {
        let mut transfers = self.0.transfers.lock().unwrap();
        *transfers.get_mut(&self.1).unwrap() -= 1;
    }
}

async fn handle(mut socket: TcpStream, state: &Arc<State>) -> std::io::Result<()> {
    let mut request = Vec::new();
    while !request.ends_with(b"\r\n\r\n") {
        if socket.read_buf(&mut request).await? == 0 {
            return Ok(());
        }
    }
    let request = String::from_utf8(request).unwrap();
    let path = request.split(' ').nth(1).unwrap().to_owned();
    let header = |name: &str| {
        request
            .lines()
            .filter_map(|line| line.split_once(':'))
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.trim().to_owned())
    };
    let (range, if_range) = (header("range"), header("if-range"));
    let manners = state.manners.borrow().clone();

    let before = state.counted.fetch_add(1, Ordering::SeqCst);
    let over = manners.cap > 0 && before >= manners.cap;
    let _counted = Counted {
        state: state.clone(),
        was_let_in: !over,
    };

    let number = state.replies.fetch_add(1, Ordering::SeqCst);
    let etag = match manners.etag {
        Etag::Fixed(tag) => tag.to_owned(),
        Etag::PerReply => format!("\"reply-{number}\""),
    };
    let confirmed = match (&if_range, manners.if_range) {
        (None, _) | (_, IfRange::Ignored) => true,
        (Some(_), IfRange::WholeFile) => false,
        (Some(tag), IfRange::Honoured) => *tag == etag,
    };
    let asked = range
        .as_deref()
        .filter(|_| manners.ranges && confirmed)
        .and_then(|range| range.strip_prefix("bytes=")?.split_once('-'))
        .map(|(start, end)| (start.parse().unwrap(), end.parse::<usize>().unwrap()));
    let is_part = range.as_deref().is_some_and(|range| range != "bytes=0-0");
    let part = 1 + state
        .parts
        .fetch_add(usize::from(is_part), Ordering::SeqCst);
    let by_chance =
        is_part && manners.resets_every > 0 && part.is_multiple_of(manners.resets_every);
    let status = match asked {
        _ if by_chance => HANGS_UP,
        _ if path != manners.alive => manners.dead_status,
        _ if over => manners.cap_status,
        Some(_) => 206,
        None => 200,
    };
    state.log.lock().unwrap().push(Asked {
        at: Instant::now(),
        path: path.clone(),
        range,
        if_range,
        status,
    });
    if number >= manners.answers {
        // Until the client hangs up.
        return socket.read_buf(&mut Vec::new()).await.map(|_| ());
    }

    if status == HANGS_UP {
        return socket.set_zero_linger();
    }

    let mut head = format!("HTTP/1.1 {status} Whatever\r\nConnection: close\r\n");
    if status >= 400 {
        head.push_str("Content-Length: 0\r\n\r\n");
        return socket.write_all(head.as_bytes()).await;
    }
    let (start, end) = asked.unwrap_or((0, state.len - 1));
    let end = end.min(state.len - 1);
    head.push_str(&format!("Content-Length: {}\r\n", end + 1 - start));
    head.push_str(&format!("ETag: {etag}\r\n"));
    if let Some(date) = manners.last_modified {
        head.push_str(&format!("Last-Modified: {date}\r\n"));
    }
    if status == 206 {
        let len = state.len;
        head.push_str(&format!("Content-Range: bytes {start}-{end}/{len}\r\n"));
    }
    head.push_str("\r\n");
    let _transfer = Transfer::start(state, path);
    socket.write_all(head.as_bytes()).await?;

    let body = {
        let mut bodies = state.bodies.lock().unwrap();
        let body = bodies
            .entry(manners.version)
            .or_insert_with(|| Arc::new(content(manners.version, state.len)));
        body.clone()
    };
    let mut body = &body[start..=end];
    if manners.cut_after > 0 {
        body = &body[..body.len().min(manners.cut_after)];
    }
    let mut sent = 0;
    let mut changes = state.manners.subscribe();
    for piece in body.chunks(16 * 1024) {
        socket.write_all(piece).await?;
        state.sent.fetch_add(piece.len(), Ordering::SeqCst);
        sent += piece.len();
        let _ = changes.wait_for(|manners| sent < manners.held_at).await;
        // Looked up again each time: a test can speed the server up.
        let delay = {
            let manners = state.manners.borrow();
            let slow = start < manners.slow_before;
            manners.chunk_delay
                + if slow {
                    manners.slow_delay
                } else {
                    Duration::ZERO
                }
        };
        if !delay.is_zero() {
            tokio::time::sleep(delay).await;
        }
    }
    socket.flush().await
}

/// A folder of its own per test, removed when dropped.
pub(crate) struct TempDir(PathBuf);

impl TempDir {
    pub(crate) fn new(name: &str) -> Self {
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
            .join(format!("odd-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    pub(crate) fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
