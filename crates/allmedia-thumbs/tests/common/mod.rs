//! What the tests share: a folder of their own, and a server that misbehaves.
//! Plain replies come from `allmedia-testkit`.

// Each test file uses a part of this.
#![allow(dead_code, unreachable_pub)]

use std::{
    env, fs,
    path::{Path, PathBuf},
    process,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use allmedia_net::{Net, NetConfig, Url};
use allmedia_testkit::{Page, PageServer};
use allmedia_thumbs::{Limits, ThumbRequest, Thumbs};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::Semaphore,
    time::{sleep, timeout},
};

pub const JPEG: &[u8] = include_bytes!("../pictures/baseline.jpg");
pub const PNG: &[u8] = include_bytes!("../pictures/plain.png");
pub const LOSSY: &[u8] = include_bytes!("../pictures/lossy.webp");
pub const LOSSLESS: &[u8] = include_bytes!("../pictures/lossless.webp");
pub const EXTENDED: &[u8] = include_bytes!("../pictures/extended.webp");
pub const GIF: &[u8] = include_bytes!("../pictures/still.gif");

/// A folder that is not there yet, and is removed with this.
pub struct TempFolder(PathBuf);

impl TempFolder {
    pub fn new(name: &str) -> Self {
        let path = env::temp_dir().join(format!("allmedia-thumbs-it-{}-{name}", process::id()));
        let _ = fs::remove_dir_all(&path);
        Self(path)
    }

    pub fn path(&self) -> &Path {
        &self.0
    }

    pub fn names(&self) -> Vec<String> {
        fs::read_dir(&self.0)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect()
    }

    pub fn thumbs(&self, limits: Limits) -> Thumbs {
        let net = Net::new(&NetConfig::default()).unwrap();
        Thumbs::new(net, self.path(), limits).unwrap()
    }
}

impl Drop for TempFolder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

pub fn url(link: &str) -> Url {
    Url::parse(link).unwrap()
}

/// A picture of a page that is on this machine, like all servers here.
pub fn local(link: &str) -> ThumbRequest {
    ThumbRequest {
        page_is_local: true,
        ..ThumbRequest::new(url(link))
    }
}

pub fn picture(path: &str, body: &[u8]) -> Page {
    Page::new(path, "image/jpeg", body)
}

pub fn asked(server: &PageServer) -> usize {
    server.request_log.lock().unwrap().len()
}

/// Ends a test that hangs. No test waits for this to pass.
pub async fn soon<F: Future>(what: F) -> F::Output {
    let done = timeout(Duration::from_secs(60), what).await;
    done.expect("still nothing after a minute")
}

/// What an [`OddServer`] does with every request.
#[derive(Clone, Copy)]
pub enum Odd {
    /// Sends this and then zeros, for as long as anybody reads.
    Endless(&'static [u8]),
    /// Sends the bytes one by one, one in a second.
    Drip(&'static [u8]),
    /// Says nothing at all.
    Silent,
    /// Waits for [`OddServer::release`], then sends the picture.
    Held(&'static [u8]),
    /// Hangs up on the first request, and sends the picture to later ones.
    AwayAtFirst(&'static [u8]),
    /// Sends half the picture at first, and all of it to later requests. It
    /// never says how much there is.
    CutAtFirst(&'static [u8]),
}

/// A server that does one odd thing.
pub struct OddServer {
    pub base: String,
    state: Arc<State>,
}

struct State {
    asked: Semaphore,
    count: AtomicUsize,
    released: Semaphore,
    sent: AtomicUsize,
    hung_up: Semaphore,
}

impl OddServer {
    pub async fn start(odd: Odd) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let state = Arc::new(State {
            asked: Semaphore::new(0),
            count: AtomicUsize::new(0),
            released: Semaphore::new(0),
            sent: AtomicUsize::new(0),
            hung_up: Semaphore::new(0),
        });
        let shared = state.clone();
        tokio::spawn(async move {
            loop {
                let (socket, _) = listener.accept().await.unwrap();
                tokio::spawn(answer(socket, odd, shared.clone()));
            }
        });
        Self { base, state }
    }

    /// Requests so far.
    pub fn count(&self) -> usize {
        self.state.count.load(Ordering::SeqCst)
    }

    /// Waits for one more request.
    pub async fn asked(&self) {
        soon(self.state.asked.acquire()).await.unwrap().forget();
    }

    /// Lets one held reply go.
    pub fn release(&self) {
        self.state.released.add_permits(1);
    }

    /// Waits until the client closes a connection.
    pub async fn hung_up(&self) {
        soon(self.state.hung_up.acquire()).await.unwrap().forget();
    }

    /// Bytes of bodies that the system took from this server.
    pub fn sent(&self) -> usize {
        self.state.sent.load(Ordering::SeqCst)
    }
}

async fn answer(mut socket: TcpStream, odd: Odd, state: Arc<State>) {
    // Small requests to this machine arrive in one piece.
    let mut buf = vec![0; 16 * 1024];
    if !matches!(socket.read(&mut buf).await, Ok(1..)) {
        return;
    }
    state.count.fetch_add(1, Ordering::SeqCst);
    state.asked.add_permits(1);
    let _ = reply(&mut socket, odd, &state).await;
    // Until the other side has closed.
    while matches!(socket.read(&mut buf).await, Ok(1..)) {}
    state.hung_up.add_permits(1);
}

async fn reply(socket: &mut TcpStream, odd: Odd, state: &State) -> std::io::Result<()> {
    const HEAD: &[u8] = b"HTTP/1.1 200 OK\r\nContent-Type: image/jpeg\r\nConnection: close\r\n\r\n";
    let sent = |n| state.sent.fetch_add(n, Ordering::SeqCst);
    match odd {
        Odd::Endless(start) => {
            socket.write_all(HEAD).await?;
            socket.write_all(start).await?;
            loop {
                sent(socket.write(&[0; 16 * 1024]).await?);
            }
        }
        Odd::Drip(bytes) => {
            socket.write_all(HEAD).await?;
            for byte in bytes {
                socket.write_all(&[*byte]).await?;
                sent(1);
                sleep(Duration::from_secs(1)).await;
            }
            Ok(())
        }
        Odd::Silent => Ok(()),
        Odd::AwayAtFirst(_) if state.count.load(Ordering::SeqCst) == 1 => socket.shutdown().await,
        Odd::CutAtFirst(picture) if state.count.load(Ordering::SeqCst) == 1 => {
            socket.write_all(HEAD).await?;
            socket.write_all(&picture[..picture.len() / 2]).await?;
            socket.shutdown().await
        }
        Odd::Held(picture) | Odd::AwayAtFirst(picture) | Odd::CutAtFirst(picture) => {
            if matches!(odd, Odd::Held(_)) {
                state.released.acquire().await.unwrap().forget();
            }
            socket.write_all(HEAD).await?;
            socket.write_all(picture).await?;
            socket.shutdown().await
        }
    }
}
