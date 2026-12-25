//! Small trackers on 127.0.0.1, for tests only.

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use allmedia_torrent::tracker::udp::{Request, Response};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream, UdpSocket};
use tokio::time::Instant;

/// An HTTP server that notes what it is asked. It answers each request with
/// the bytes `answer` gives and closes the connection.
pub(crate) struct HttpTracker {
    pub(crate) address: SocketAddr,
    /// The path and query of every request, as they came.
    asked: Arc<Mutex<Vec<String>>>,
}

impl HttpTracker {
    pub(crate) async fn start(answer: impl Fn(&str) -> Vec<u8> + Send + Sync + 'static) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let asked = Arc::new(Mutex::new(Vec::new()));
        let notes = asked.clone();
        let answer = Arc::new(answer);
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let (notes, answer) = (notes.clone(), answer.clone());
                tokio::spawn(async move {
                    let target = read_target(&mut socket).await;
                    notes.lock().unwrap().push(target.clone());
                    // The client may have gone.
                    let _ = socket.write_all(&answer(&target)).await;
                    let _ = socket.shutdown().await;
                });
            }
        });
        Self { address, asked }
    }

    /// One that answers every request with this body.
    pub(crate) async fn saying(body: &'static [u8]) -> Self {
        Self::start(move |_| ok(body)).await
    }

    pub(crate) fn link(&self, path_and_query: &str) -> String {
        format!("http://{}{path_and_query}", self.address)
    }

    pub(crate) fn asked(&self) -> Vec<String> {
        self.asked.lock().unwrap().clone()
    }

    /// The value of `event` in every request, `-` where there was none.
    pub(crate) fn events(&self) -> Vec<String> {
        let event = |target: &String| parameter(target, "event").unwrap_or("-").to_owned();
        self.asked().iter().map(event).collect()
    }
}

/// A successful HTTP response.
pub(crate) fn ok(body: &[u8]) -> Vec<u8> {
    response("200 OK", body)
}

pub(crate) fn response(status: &str, body: &[u8]) -> Vec<u8> {
    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    [head.as_bytes(), body].concat()
}

/// Reads the head of a request and gives what stands between its first two
/// spaces.
pub(crate) async fn read_target(socket: &mut TcpStream) -> String {
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        match socket.read_u8().await {
            Ok(byte) => head.push(byte),
            Err(_) => break,
        }
    }
    let head = String::from_utf8(head).unwrap();
    head.split(' ').nth(1).unwrap_or_default().to_owned()
}

/// The value of a query parameter as it stands in the link.
pub(crate) fn parameter<'a>(target: &'a str, name: &str) -> Option<&'a str> {
    let (_, query) = target.split_once('?')?;
    let mut pairs = query.split('&').filter_map(|pair| pair.split_once('='));
    pairs.find(|(key, _)| *key == name).map(|(_, value)| value)
}

/// A UDP socket that notes what it is asked and sends the packets `answer`
/// gives for it. `answer` also gets the number of the packet, from 0.
pub(crate) struct UdpTracker {
    pub(crate) address: SocketAddr,
    asked: Arc<Mutex<Vec<(Instant, Request)>>>,
}

impl UdpTracker {
    pub(crate) async fn start(
        answer: impl FnMut(usize, &Request) -> Vec<Vec<u8>> + Send + 'static,
    ) -> Self {
        Self::start_on("127.0.0.1:0", answer).await.unwrap()
    }

    pub(crate) async fn start_on(
        address: &str,
        mut answer: impl FnMut(usize, &Request) -> Vec<Vec<u8>> + Send + 'static,
    ) -> std::io::Result<Self> {
        let socket = UdpSocket::bind(address).await?;
        let address = socket.local_addr()?;
        let asked = Arc::new(Mutex::new(Vec::new()));
        let notes = asked.clone();
        tokio::spawn(async move {
            let mut buffer = vec![0; 2_048];
            for number in 0.. {
                let Ok((length, client)) = socket.recv_from(&mut buffer).await else {
                    break;
                };
                let request = Request::read(&buffer[..length]).unwrap();
                notes
                    .lock()
                    .unwrap()
                    .push((Instant::now(), request.clone()));
                for packet in answer(number, &request) {
                    socket.send_to(&packet, client).await.unwrap();
                }
            }
        });
        Ok(Self { address, asked })
    }

    pub(crate) fn link(&self, path_and_query: &str) -> String {
        format!("udp://{}{path_and_query}", self.address)
    }

    pub(crate) fn asked(&self) -> Vec<Request> {
        let asked = self.asked.lock().unwrap();
        asked.iter().map(|(_, request)| request.clone()).collect()
    }

    /// When each packet came.
    pub(crate) fn times(&self) -> Vec<Instant> {
        let asked = self.asked.lock().unwrap();
        asked.iter().map(|(time, _)| *time).collect()
    }

    /// One letter for each packet: connect, announce, scrape.
    pub(crate) fn kinds(&self) -> String {
        let kind = |request: &Request| match request {
            Request::Connect { .. } => 'c',
            Request::Announce { .. } => 'a',
            Request::Scrape { .. } => 's',
        };
        self.asked().iter().map(kind).collect()
    }
}

/// The id a well-behaved tracker gives out.
pub(crate) const CONNECTION: u64 = 0x1122_3344_5566_7788;

/// What a well-behaved tracker answers: an interval of 900 seconds and
/// `peers`.
pub(crate) fn proper(request: &Request, peers: &[&str]) -> Response {
    match request {
        Request::Connect { transaction_id } => Response::Connect {
            transaction_id: *transaction_id,
            connection_id: CONNECTION,
        },
        Request::Announce {
            connection_id,
            transaction_id,
            ..
        } => {
            assert_eq!(*connection_id, CONNECTION);
            Response::Announce {
                transaction_id: *transaction_id,
                interval: 900,
                leechers: 2,
                seeders: 1,
                peers: peers.iter().map(|peer| peer.parse().unwrap()).collect(),
            }
        }
        Request::Scrape {
            transaction_id,
            info_hashes,
            ..
        } => Response::Scrape {
            transaction_id: *transaction_id,
            swarms: vec![Default::default(); info_hashes.len()],
        },
    }
}
