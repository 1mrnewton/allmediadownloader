//! A server with TLS that speaks HTTP/1.1, HTTP/2 or both, and counts the TCP
//! connections it gets. Its certificate is made anew for each server.

use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use allmedia_net::Url;
use ring::{
    rand::SystemRandom,
    signature::{ECDSA_P256_SHA256_ASN1_SIGNING, EcdsaKeyPair, KeyPair},
};
use rustls::{
    ServerConfig,
    pki_types::{CertificateDer, PrivatePkcs8KeyDer},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::watch,
};
use tokio_rustls::{TlsAcceptor, server::TlsStream};

/// What the server speaks, and what it does with one who can't.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Speaks {
    Both,
    Http1,
    /// Without HTTP/2 in common there is no secure connection.
    Http2,
    /// Takes the connection and hangs up.
    Http2OrHangsUp,
    /// Answers HTTP/1.1 with `505 HTTP Version Not Supported`.
    Http2OrSays505,
}

pub(crate) struct Server {
    pub(crate) base: Url,
    /// To trust, in DER form.
    pub(crate) certificate: Vec<u8>,
    pub(crate) state: Arc<State>,
}

/// What a client asked for: version, path and `Range`.
pub(crate) type Asked = (http::Version, String, Option<String>);

#[derive(Default)]
pub(crate) struct State {
    /// Taken ones, not those it hung up on at once.
    pub(crate) connections: AtomicUsize,
    /// How many are open now, and how many may be. 0: any number.
    open: AtomicUsize,
    pub(crate) most_open: AtomicUsize,
    /// It hangs up on the one after so many taken ones. 0: on none.
    pub(crate) hang_up_after: AtomicUsize,
    /// Hung up on at once.
    pub(crate) refused: AtomicUsize,
    pub(crate) asked: Mutex<Vec<Asked>>,
    /// Requests that wait to be answered.
    waiting: watch::Sender<usize>,
}

/// `/to/<link>` redirects to the link. `/together/<n>/...` is the file, but no
/// answer to a range of more than one byte is given before `n` of them were
/// asked for. Any other path is the file.
pub(crate) async fn serve(speaks: Speaks, body: Arc<Vec<u8>>) -> Server {
    let (certificate, key) = certificate();
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut config = ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![certificate.clone()], key.into())
        .unwrap();
    config.alpn_protocols = match speaks {
        Speaks::Http1 => vec![b"http/1.1".to_vec()],
        Speaks::Http2 => vec![b"h2".to_vec()],
        _ => vec![b"h2".to_vec(), b"http/1.1".to_vec()],
    };
    let acceptor = TlsAcceptor::from(Arc::new(config));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("https://{}/", listener.local_addr().unwrap());
    let state = Arc::new(State::default());
    let seen = state.clone();
    tokio::spawn(async move {
        loop {
            let (socket, _) = listener.accept().await.unwrap();
            let Some(open) = Open::take(&seen) else {
                continue;
            };
            let (acceptor, state, body) = (acceptor.clone(), seen.clone(), body.clone());
            tokio::spawn(async move {
                let _open = open;
                let Ok(socket) = acceptor.accept(socket).await else {
                    return;
                };
                if socket.get_ref().1.alpn_protocol() == Some(b"h2") {
                    http2(socket, state, body).await;
                } else {
                    http1(socket, state, body, speaks).await;
                }
            });
        }
    });
    Server {
        base: Url::parse(&base).unwrap(),
        certificate: certificate.to_vec(),
        state,
    }
}

/// One connection, for as long as it is open.
struct Open(Arc<State>);

impl Open {
    /// `None` if there may be no more. Only the task that accepts connections
    /// calls this.
    fn take(state: &Arc<State>) -> Option<Self> {
        let most = state.most_open.load(Ordering::SeqCst);
        let is_full = most > 0 && state.open.load(Ordering::SeqCst) >= most;
        let after = state.hang_up_after.load(Ordering::SeqCst);
        let is_unlucky = after > 0 && state.connections.load(Ordering::SeqCst) == after;
        if is_unlucky {
            state.hang_up_after.store(0, Ordering::SeqCst);
        }
        if is_full || is_unlucky {
            state.refused.fetch_add(1, Ordering::SeqCst);
            return None;
        }
        state.connections.fetch_add(1, Ordering::SeqCst);
        state.open.fetch_add(1, Ordering::SeqCst);
        Some(Self(state.clone()))
    }
}

impl Drop for Open {
    fn drop(&mut self) {
        self.0.open.fetch_sub(1, Ordering::SeqCst);
    }
}

impl State {
    pub(crate) fn asked(&self) -> Vec<Asked> {
        self.asked.lock().unwrap().clone()
    }

    /// The answer to one request: status, headers, and what of the file.
    async fn answer(
        &self,
        version: http::Version,
        path: &str,
        range: Option<&str>,
        len: usize,
    ) -> (u16, Vec<(&'static str, String)>, std::ops::Range<usize>) {
        let asked = (version, path.to_owned(), range.map(str::to_owned));
        self.asked.lock().unwrap().push(asked);
        if let Some(to) = path.strip_prefix("/to/") {
            return (302, vec![("location", to.to_owned())], 0..0);
        }
        let Some((from, to)) = range
            .and_then(|r| r.strip_prefix("bytes="))
            .and_then(|r| r.split_once('-'))
        else {
            return (200, vec![], 0..len);
        };
        let (from, to): (usize, usize) = (from.parse().unwrap(), to.parse().unwrap());
        let together = path.strip_prefix("/together/");
        if let (Some(rest), true) = (together, to > from) {
            let wanted: usize = rest.split('/').next().unwrap().parse().unwrap();
            self.waiting.send_modify(|n| *n += 1);
            let mut waiting = self.waiting.subscribe();
            let all = waiting.wait_for(|n| *n >= wanted);
            tokio::time::timeout(Duration::from_secs(30), all)
                .await
                .expect("so many requests at once")
                .unwrap();
        }
        let content_range = format!("bytes {from}-{to}/{len}");
        (206, vec![("content-range", content_range)], from..to + 1)
    }
}

async fn http1(
    mut socket: TlsStream<TcpStream>,
    state: Arc<State>,
    body: Arc<Vec<u8>>,
    speaks: Speaks,
) {
    if speaks == Speaks::Http2OrHangsUp {
        return;
    }
    let mut buf = Vec::new();
    loop {
        // One request after the other, none with a body.
        let end = loop {
            if let Some(at) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                break at;
            }
            match socket.read_buf(&mut buf).await {
                Ok(n) if n > 0 => {}
                _ => return,
            }
        };
        let head = String::from_utf8(buf.drain(..end + 4).collect()).unwrap();
        let path = head.split(' ').nth(1).unwrap();
        let range = head
            .lines()
            .filter_map(|line| line.split_once(": "))
            .find(|(name, _)| name.eq_ignore_ascii_case("range"))
            .map(|(_, value)| value);
        let (status, headers, part) = if speaks == Speaks::Http2OrSays505 {
            (505, vec![], 0..0)
        } else {
            let version = http::Version::HTTP_11;
            state.answer(version, path, range, body.len()).await
        };
        let mut reply = format!("HTTP/1.1 {status} -\r\ncontent-length: {}\r\n", part.len());
        for (name, value) in headers {
            reply.push_str(&format!("{name}: {value}\r\n"));
        }
        reply.push_str("\r\n");
        let sent = async {
            socket.write_all(reply.as_bytes()).await?;
            socket.write_all(&body[part]).await?;
            socket.flush().await
        };
        if sent.await.is_err() {
            return;
        }
    }
}

async fn http2(socket: TlsStream<TcpStream>, state: Arc<State>, body: Arc<Vec<u8>>) {
    let Ok(mut connection) = h2::server::handshake(socket).await else {
        return;
    };
    while let Some(Ok((request, mut respond))) = connection.accept().await {
        let (state, body) = (state.clone(), body.clone());
        tokio::spawn(async move {
            let range = request.headers().get("range");
            let range = range.map(|v| v.to_str().unwrap());
            let path = request.uri().path();
            let version = http::Version::HTTP_2;
            let (status, headers, part) = state.answer(version, path, range, body.len()).await;
            let mut reply = http::Response::builder().status(status);
            for (name, value) in headers {
                reply = reply.header(name, value);
            }
            let reply = reply.header("content-length", part.len());
            // The client may be gone.
            let Ok(mut stream) = respond.send_response(reply.body(()).unwrap(), false) else {
                return;
            };
            let _ = stream.send_data(body[part].to_vec().into(), true);
        });
    }
}

/// A certificate for `127.0.0.1`, signed with its own key.
fn certificate() -> (CertificateDer<'static>, PrivatePkcs8KeyDer<'static>) {
    let random = SystemRandom::new();
    let algorithm = &ECDSA_P256_SHA256_ASN1_SIGNING;
    let key = EcdsaKeyPair::generate_pkcs8(algorithm, &random).unwrap();
    let pair = EcdsaKeyPair::from_pkcs8(algorithm, key.as_ref(), &random).unwrap();

    const SEQUENCE: u8 = 0x30;
    const INTEGER: u8 = 0x02;
    const BITS: u8 = 0x03;
    const BYTES: u8 = 0x04;
    const OID: u8 = 0x06;
    const UTC_TIME: u8 = 0x17;
    let seq = |parts: &[Vec<u8>]| der(SEQUENCE, &parts.concat());
    // Bit strings start with the number of bits that are not used.
    let bits = |bytes: &[u8]| der(BITS, &[&[0], bytes].concat());
    // ecdsa-with-SHA256, ecPublicKey, prime256v1, commonName, subjectAltName
    let ecdsa = seq(&[der(OID, &[0x2A, 0x86, 0x48, 0xCE, 0x3D, 4, 3, 2])]);
    let public_key = der(OID, &[0x2A, 0x86, 0x48, 0xCE, 0x3D, 2, 1]);
    let p256 = der(OID, &[0x2A, 0x86, 0x48, 0xCE, 0x3D, 3, 1, 7]);
    let common_name = der(OID, &[0x55, 4, 3]);
    let alt_name = der(OID, &[0x55, 29, 17]);

    let name = seq(&[der(0x31, &seq(&[common_name, der(0x0C, b"test server")]))]);
    let to_sign = seq(&[
        // Version 3.
        der(0xA0, &der(INTEGER, &[2])),
        der(INTEGER, &[1]),
        ecdsa.clone(),
        name.clone(),
        seq(&[
            der(UTC_TIME, b"200101000000Z"),
            der(UTC_TIME, b"490101000000Z"),
        ]),
        name,
        seq(&[seq(&[public_key, p256]), bits(pair.public_key().as_ref())]),
        der(
            0xA3,
            &seq(&[seq(&[
                alt_name,
                der(BYTES, &seq(&[der(0x87, &[127, 0, 0, 1])])),
            ])]),
        ),
    ]);
    let signature = pair.sign(&random, &to_sign).unwrap();
    let certificate = seq(&[to_sign, ecdsa, bits(signature.as_ref())]);
    (certificate.into(), key.as_ref().to_vec().into())
}

/// One value of ASN.1 in DER form.
fn der(tag: u8, content: &[u8]) -> Vec<u8> {
    let len = content.len();
    let mut out = vec![tag];
    match len {
        0..0x80 => out.push(len as u8),
        0x80..0x100 => out.extend([0x81, len as u8]),
        _ => out.extend([0x82, (len >> 8) as u8, len as u8]),
    }
    out.extend(content);
    out
}
