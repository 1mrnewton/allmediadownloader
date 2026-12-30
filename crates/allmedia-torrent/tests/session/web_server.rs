//! A small web server on 127.0.0.1 with the files of a torrent.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::ops::Range;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio::time::{Instant, sleep};

use crate::storage_support::Torrent;
use crate::support::LIMIT;

/// A request, as it came.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Ask {
    /// Without escapes.
    pub(crate) path: String,
    /// What follows a `?`.
    pub(crate) query: String,
    /// Which bytes of the file are wanted. All of them if that is not said.
    pub(crate) range: Range<usize>,
    /// The header for a login.
    pub(crate) login: Option<String>,
}

/// What the server does with a request.
pub(crate) enum Does {
    /// What it should.
    Serve,
    /// It gives a status such as `404 Not Found`, with these header lines.
    Refuse(&'static str, &'static str),
    /// It sends the whole file whatever is asked for.
    Whole,
    /// It says nothing until the other side goes.
    Nothing,
    /// It waits for this to be true, and serves then.
    Wait(watch::Receiver<bool>),
    /// It leads somewhere else.
    Redirect(String),
    /// It goes after so many bytes.
    Cut(usize),
    /// It sends so many bytes, and then nothing until the other side goes.
    Stall(usize),
    /// It sends one good byte after another, with this pause between them.
    Trickle(Duration),
    /// It sends other bytes than those of the file.
    Spoil,
}

type Behaviour = dyn Fn(usize, &Ask) -> Does + Send + Sync;

struct Shared {
    files: BTreeMap<String, Vec<u8>>,
    asks: Mutex<Vec<Ask>>,
    connections: AtomicUsize,
    /// Is told which request this is, from 0 on.
    behaviour: Box<Behaviour>,
}

pub(crate) struct WebServer {
    pub(crate) address: SocketAddr,
    shared: Arc<Shared>,
    task: JoinHandle<()>,
}

impl WebServer {
    /// One that has these files, by their paths without escapes.
    pub(crate) async fn with(
        files: BTreeMap<String, Vec<u8>>,
        behaviour: impl Fn(usize, &Ask) -> Does + Send + Sync + 'static,
    ) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let shared = Arc::new(Shared {
            files,
            asks: Mutex::default(),
            connections: AtomicUsize::new(0),
            behaviour: Box::new(behaviour),
        });
        let all = shared.clone();
        let task = tokio::spawn(async move {
            while let Ok((socket, _)) = listener.accept().await {
                all.connections.fetch_add(1, Ordering::Relaxed);
                let all = all.clone();
                tokio::spawn(async move {
                    // The other side may go at any time.
                    let _ = answer(socket, &all).await;
                });
            }
        });
        Self {
            address,
            shared,
            task,
        }
    }

    /// One that has all files of the torrent below `/`.
    pub(crate) async fn of(
        torrent: &Torrent,
        behaviour: impl Fn(usize, &Ask) -> Does + Send + Sync + 'static,
    ) -> Self {
        Self::with(files(torrent), behaviour).await
    }

    /// One that does as it should.
    pub(crate) async fn good(torrent: &Torrent) -> Self {
        Self::of(torrent, |_, _| Does::Serve).await
    }

    pub(crate) fn link(&self, path: &str) -> String {
        format!("http://{}{path}", self.address)
    }

    pub(crate) fn asks(&self) -> Vec<Ask> {
        self.shared.asks.lock().unwrap().clone()
    }

    /// Waits until so many requests have come.
    pub(crate) async fn until_asked(&self, many: usize) {
        let end = Instant::now() + LIMIT;
        while self.asks().len() < many {
            assert!(Instant::now() < end, "{:?}", self.asks());
            sleep(Duration::from_millis(5)).await;
        }
    }

    /// The files that were asked for, and which bytes, in this order.
    pub(crate) fn ranges(&self) -> Vec<(String, Range<usize>)> {
        let mut ranges: Vec<_> = self
            .asks()
            .into_iter()
            .map(|ask| (ask.path, ask.range))
            .collect();
        ranges.sort_by_key(|(path, range)| (path.clone(), range.start, range.end));
        ranges
    }

    pub(crate) fn connections(&self) -> usize {
        self.shared.connections.load(Ordering::Relaxed)
    }

    /// Those who are being answered go on until the other side goes.
    pub(crate) fn stop(self) {
        self.task.abort();
    }
}

/// The files of a torrent by their paths, as a server has them.
pub(crate) fn files(torrent: &Torrent) -> BTreeMap<String, Vec<u8>> {
    let info = &torrent.info;
    let files = info.files().iter().zip(&torrent.files);
    let files = files.filter(|(file, _)| !file.is_padding());
    files
        .map(|(file, data)| {
            let path = match info.is_single_file() {
                true => format!("/{}", info.name()),
                false => format!("/{}/{}", info.name(), file.path().join("/")),
            };
            (path, data.clone())
        })
        .collect()
}

async fn answer(mut socket: TcpStream, all: &Shared) -> std::io::Result<()> {
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        head.push(socket.read_u8().await?);
    }
    let head = String::from_utf8(head).unwrap();
    let target = head.split(' ').nth(1).unwrap();
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let path = without_escapes(path);
    let header = |name: &str| {
        let mut lines = head.lines().filter_map(|line| line.split_once(": "));
        let found = lines.find(|(found, _)| found.eq_ignore_ascii_case(name));
        found.map(|(_, value)| value.to_owned())
    };
    assert_eq!(header("accept-encoding").as_deref(), Some("identity"));
    let file = all.files.get(&path);
    let length = file.map_or(0, Vec::len);
    let range = header("range").map_or(0..length, |range| {
        let range = range.strip_prefix("bytes=").unwrap();
        let (first, last) = range.split_once('-').unwrap();
        first.parse().unwrap()..last.parse::<usize>().unwrap() + 1
    });
    let ask = Ask {
        path,
        query: query.to_owned(),
        range: range.clone(),
        login: header("authorization"),
    };
    let number = {
        let mut asks = all.asks.lock().unwrap();
        asks.push(ask.clone());
        asks.len() - 1
    };

    let does = (all.behaviour)(number, &ask);
    let refuse = |status: &str, more: &str| {
        format!("HTTP/1.1 {status}\r\n{more}Content-Length: 3\r\nConnection: close\r\n\r\nno\n")
    };
    if let Does::Wait(mut gate) = does {
        let gone = &mut [0; 1];
        tokio::select! {
            opened = gate.wait_for(|is_open| *is_open) => drop(opened),
            _ = socket.read(gone) => return Ok(()),
        }
        return serve(&mut socket, file, range, false, usize::MAX, false).await;
    }
    match does {
        Does::Refuse(status, more) => {
            socket.write_all(refuse(status, more).as_bytes()).await?;
        }
        Does::Redirect(to) => {
            let more = format!("Location: {to}\r\n");
            socket
                .write_all(refuse("302 Found", &more).as_bytes())
                .await?;
        }
        Does::Nothing => {
            // Until the other side goes.
            let _ = socket.read(&mut [0; 1]).await?;
        }
        Does::Whole => serve(&mut socket, file, range, true, usize::MAX, false).await?,
        Does::Cut(after) => serve(&mut socket, file, range, false, after, false).await?,
        Does::Stall(after) => {
            serve(&mut socket, file, range, false, after, false).await?;
            let _ = socket.read(&mut [0; 1]).await?;
        }
        Does::Trickle(pause) => {
            serve(&mut socket, file, range.clone(), false, 0, false).await?;
            for byte in &file.unwrap()[range] {
                socket.write_all(&[*byte]).await?;
                sleep(pause).await;
            }
        }
        Does::Spoil => serve(&mut socket, file, range, false, usize::MAX, true).await?,
        Does::Serve | Does::Wait(_) => {
            serve(&mut socket, file, range, false, usize::MAX, false).await?;
        }
    }
    Ok(())
}

async fn serve(
    socket: &mut TcpStream,
    file: Option<&Vec<u8>>,
    range: Range<usize>,
    is_whole: bool,
    most: usize,
    is_spoilt: bool,
) -> std::io::Result<()> {
    let Some(file) = file else {
        let none = "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
        return socket.write_all(none.as_bytes()).await;
    };
    let whole = file.len();
    let (range, head) = if is_whole {
        (0..whole, "HTTP/1.1 200 OK\r\n".to_owned())
    } else if range.start >= whole {
        let head =
            format!("HTTP/1.1 416 Range Not Satisfiable\r\nContent-Range: bytes */{whole}\r\n");
        (0..0, head)
    } else {
        let range = range.start..range.end.min(whole);
        let head = format!(
            "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {}-{}/{whole}\r\n",
            range.start,
            range.end - 1
        );
        (range, head)
    };
    let length = range.len();
    let head = format!("{head}Content-Length: {length}\r\nConnection: close\r\n\r\n");
    socket.write_all(head.as_bytes()).await?;
    let mut body = file[range].to_vec();
    if is_spoilt {
        body.iter_mut().for_each(|byte| *byte ^= 0x55);
    }
    body.truncate(most);
    socket.write_all(&body).await
}

fn without_escapes(path: &str) -> String {
    let mut bytes = Vec::new();
    let mut rest = path.bytes();
    while let Some(byte) = rest.next() {
        if byte == b'%' {
            let digits = [rest.next().unwrap(), rest.next().unwrap()];
            let digits = std::str::from_utf8(&digits).unwrap();
            bytes.push(u8::from_str_radix(digits, 16).unwrap());
        } else {
            assert!(byte.is_ascii_graphic());
            bytes.push(byte);
        }
    }
    String::from_utf8(bytes).unwrap()
}
