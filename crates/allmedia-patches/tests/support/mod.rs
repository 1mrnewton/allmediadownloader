//! A server whose one answer can be changed, and what the tests share.

use std::{
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};

use allmedia_net::{Net, NetConfig, RetryPolicy, Url};
use allmedia_patches::{Config, Patches};
use allmedia_signed::{Kind, SigningKey};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::Barrier,
};

/// A key that exists for the length of one test.
pub fn test_key() -> SigningKey {
    SigningKey::from_pkcs8(&SigningKey::generate().expect("a key")).expect("a key")
}

/// A signed file that sets `doc_id` of `instagram`.
pub fn signed(key: &SigningKey, serial: u64, doc_id: &str) -> Vec<u8> {
    let payload = format!(r#"{{"patches": {{"instagram": {{"doc_id": "{doc_id}"}}}}}}"#);
    sign(key, serial, &payload)
}

pub fn sign(key: &SigningKey, serial: u64, payload: &str) -> Vec<u8> {
    key.sign(Kind::Patches, serial, payload.as_bytes())
        .expect("a signed file")
}

#[derive(Clone)]
pub enum Answer {
    /// `200` with this ETag, or `304` to who has it already.
    File(Vec<u8>, Option<&'static str>),
    /// The same, once the barrier has let it through.
    Together(Vec<u8>, Arc<Barrier>),
    Status(&'static str),
    /// `503` and this `Retry-After`.
    Busy(&'static str),
    Redirect(String),
    /// Only the headers of so many bytes.
    Announce(usize),
    /// Bytes without an end, and without a word on how many.
    Endless,
    /// A byte now and then, without an end.
    Trickle,
    /// The connection is taken and nothing is said.
    Silence,
}

pub struct Site {
    pub url: Url,
    answer: Arc<Mutex<Answer>>,
    /// The `If-None-Match` of every request.
    asked: Arc<Mutex<Vec<Option<String>>>>,
}

impl Site {
    pub async fn new(answer: Answer) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("a port");
        let address = listener.local_addr().expect("an address");
        let url = Url::parse(&format!("http://{address}/patches.signed")).expect("a link");
        let answer = Arc::new(Mutex::new(answer));
        let asked = Arc::new(Mutex::new(Vec::new()));
        let (answers, log) = (answer.clone(), asked.clone());
        tokio::spawn(async move {
            while let Ok((socket, _)) = listener.accept().await {
                let (answers, log) = (answers.clone(), log.clone());
                tokio::spawn(async move {
                    let _ = serve(socket, &answers, &log).await;
                });
            }
        });
        Self { url, answer, asked }
    }

    pub fn answers(&self, answer: Answer) {
        *self.answer.lock().expect("the answer") = answer;
    }

    pub fn publishes(&self, file: &[u8]) {
        self.answers(Answer::File(file.to_vec(), None));
    }

    /// The `If-None-Match` of every request since the last call.
    pub fn asked(&self) -> Vec<Option<String>> {
        std::mem::take(&mut *self.asked.lock().expect("the log"))
    }
}

async fn serve(
    mut socket: TcpStream,
    answer: &Mutex<Answer>,
    log: &Mutex<Vec<Option<String>>>,
) -> std::io::Result<()> {
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        head.push(socket.read_u8().await?);
    }
    let head = String::from_utf8_lossy(&head).into_owned();
    let known = head.lines().find_map(|line| {
        let (name, value) = line.split_once(':')?;
        name.eq_ignore_ascii_case("if-none-match")
            .then(|| value.trim().to_owned())
    });
    log.lock().expect("the log").push(known.clone());

    let answer = answer.lock().expect("the answer").clone();
    let answer = match answer {
        Answer::Together(file, barrier) => {
            barrier.wait().await;
            Answer::File(file, None)
        }
        other => other,
    };
    let mut body = Vec::new();
    let head = match &answer {
        Answer::File(_, Some(etag)) if known.as_deref() == Some(etag) => {
            "304 Not Modified\r\n".to_owned()
        }
        Answer::File(file, etag) => {
            body.clone_from(file);
            let etag = etag.map_or(String::new(), |etag| format!("ETag: {etag}\r\n"));
            format!("200 OK\r\n{etag}Content-Length: {}\r\n", file.len())
        }
        Answer::Status(status) => format!("{status}\r\nContent-Length: 0\r\n"),
        Answer::Busy(wait) => {
            format!("503 Busy\r\nRetry-After: {wait}\r\nContent-Length: 0\r\n")
        }
        Answer::Redirect(to) => format!("302 Found\r\nLocation: {to}\r\nContent-Length: 0\r\n"),
        Answer::Announce(len) => format!("200 OK\r\nContent-Length: {len}\r\n"),
        Answer::Endless | Answer::Trickle => "200 OK\r\n".to_owned(),
        Answer::Together(..) => unreachable!("it is a file by now"),
        Answer::Silence => {
            tokio::time::sleep(Duration::from_secs(60)).await;
            return Ok(());
        }
    };
    let head = format!("HTTP/1.1 {head}Connection: close\r\n\r\n");
    socket.write_all(head.as_bytes()).await?;
    socket.write_all(&body).await?;
    match answer {
        Answer::Endless => loop {
            socket.write_all(&[b'x'; 16 * 1024]).await?;
        },
        Answer::Trickle => loop {
            socket.write_all(b"x").await?;
            tokio::time::sleep(Duration::from_millis(20)).await;
        },
        Answer::Announce(_) => {
            tokio::time::sleep(Duration::from_secs(60)).await;
            Ok(())
        }
        _ => socket.shutdown().await,
    }
}

/// A folder in `target`, gone after the test.
pub struct Folder(pub PathBuf);

impl Folder {
    pub fn new(name: &str) -> Self {
        let name = format!("patches-{name}-{}", std::process::id());
        let path = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
        let _ = fs::remove_dir_all(&path);
        Self(path)
    }

    pub fn signed(&self) -> PathBuf {
        self.0.join("patches.signed")
    }

    pub fn note(&self) -> PathBuf {
        self.0.join("patches.seen.json")
    }

    /// Every file and what is in it, except the locks.
    pub fn content(&self) -> Vec<(PathBuf, Vec<u8>)> {
        let mut files: Vec<_> = fs::read_dir(&self.0)
            .expect("the cache folder")
            .map(|entry| entry.expect("an entry").path())
            .filter(|path| path.extension().is_none_or(|end| end != "lock"))
            .map(|path| {
                let content = fs::read(&path).expect("a file");
                (path, content)
            })
            .collect();
        files.sort();
        files
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

pub fn config(source: Option<&Url>, folder: &Folder, keys: &[&SigningKey]) -> Config {
    let net = Net::new(&NetConfig {
        retry: RetryPolicy::NONE,
        ..NetConfig::default()
    })
    .expect("a client");
    let mut config = Config::new(net, &folder.0, "0.3.0".parse().expect("a version"));
    config.source = source.cloned();
    config.keys = keys.iter().map(|key| key.public()).collect();
    config
}

/// The app as it starts.
pub fn start(source: &Url, folder: &Folder, keys: &[&SigningKey]) -> Patches {
    Patches::new(config(Some(source), folder, keys))
}

pub fn doc_id(patches: &Patches) -> String {
    let default = "the default";
    patches
        .values()
        .str("instagram", "doc_id", default)
        .to_owned()
}
