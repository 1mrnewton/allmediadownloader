//! Shared by the test files; not every file uses all of it.
#![allow(dead_code, clippy::unwrap_used)]

use std::{
    env,
    ffi::OsStr,
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    process::{self, Child, ChildStdin, Command, Stdio},
    sync::{
        atomic::{AtomicU32, Ordering},
        mpsc,
    },
    thread::{self, JoinHandle},
    time::Duration,
};

use allmedia_ipc::{Claim, Endpoint, Listener, claim};
use serde_json::{Value, json};

pub(crate) const HOST: &str = env!("CARGO_BIN_EXE_allmedia-native-host");

/// Our add-on for Firefox.
pub(crate) const ADD_ON: &str = "allmedia@1mrnewton.github.io";

/// Longer than the host takes for anything.
pub(crate) const LIMIT: Duration = Duration::from_secs(60);

/// Every text of a link that must not show up in the log has this in it.
pub(crate) const SECRET: &str = "s3cr3t";

/// A folder under `target/` that goes with the test.
pub(crate) struct Folder(PathBuf);

impl Folder {
    pub(crate) fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let number = NEXT.fetch_add(1, Ordering::Relaxed);
        let path =
            Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("nh-{}-{number}", process::id()));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    pub(crate) fn path(&self) -> &Path {
        &self.0
    }

    pub(crate) fn endpoint(&self) -> Endpoint {
        Endpoint::new(&self.0).unwrap()
    }

    pub(crate) async fn listen(&self) -> Listener {
        match claim(&self.endpoint()).await.unwrap() {
            Claim::Primary(listener) => listener,
            Claim::Secondary(_) => panic!("another process is the app"),
        }
    }

    /// The lines that the helper wrote to one of its files.
    pub(crate) fn lines(&self, file: &str) -> Vec<String> {
        let text = fs::read_to_string(self.0.join(file)).unwrap_or_default();
        text.lines().map(str::to_owned).collect()
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// The real program, as a browser runs it. When it is finished, its whole
/// output has been checked: only framed answers on stdout, and nothing of a
/// link on stderr.
pub(crate) struct Host {
    child: Child,
    input: Option<ChildStdin>,
    answers: mpsc::Receiver<Value>,
    /// What stays of stdout when all answers are taken off, which is nothing.
    output: JoinHandle<Vec<u8>>,
    log: JoinHandle<String>,
}

impl Host {
    /// For the app whose data are in `folder`. A test that starts none must
    /// not start the real one either, so there is always an `ALLMEDIA_APP`.
    pub(crate) fn start(folder: &Folder) -> Self {
        Self::run(Self::command(folder))
    }

    /// As Firefox starts it for the add-on `id`.
    pub(crate) fn for_add_on(folder: &Folder, id: &str) -> Self {
        let manifest = folder.path().join("app.allmedia.host.json");
        Self::run(Self::command_with(
            folder,
            [manifest.as_os_str(), id.as_ref()],
        ))
    }

    pub(crate) fn command(folder: &Folder) -> Command {
        Self::command_with(
            folder,
            ["chrome-extension://abcdefghijklmnopabcdefghijklmnop/"],
        )
    }

    fn command_with(folder: &Folder, args: impl IntoIterator<Item = impl AsRef<OsStr>>) -> Command {
        let mut command = Command::new(HOST);
        command
            .args(args)
            .env("ALLMEDIA_DATA_DIR", folder.path())
            .env("ALLMEDIA_APP", folder.path().join("no-such-app"));
        command
    }

    pub(crate) fn run(mut command: Command) -> Self {
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdout = child.stdout.take().unwrap();
        let mut stderr = child.stderr.take().unwrap();
        let (sender, answers) = mpsc::channel();
        let output = thread::spawn(move || {
            let mut rest = Vec::new();
            let mut chunk = [0; 4096];
            loop {
                match stdout.read(&mut chunk).unwrap() {
                    0 => return rest,
                    read => rest.extend(&chunk[..read]),
                }
                while let Some(answer) = take_frame(&mut rest) {
                    let _ = sender.send(answer);
                }
            }
        });
        let log = thread::spawn(move || {
            let mut log = String::new();
            stderr.read_to_string(&mut log).unwrap();
            log
        });
        Self {
            input: child.stdin.take(),
            child,
            answers,
            output,
            log,
        }
    }

    pub(crate) fn pid(&self) -> u32 {
        self.child.id()
    }

    pub(crate) fn send_bytes(&mut self, bytes: &[u8]) {
        let input = self.input.as_mut().unwrap();
        input.write_all(bytes).unwrap();
        input.flush().unwrap();
    }

    pub(crate) fn send_text(&mut self, text: &str) {
        let length = u32::try_from(text.len()).unwrap();
        self.send_bytes(&[&length.to_ne_bytes(), text.as_bytes()].concat());
    }

    pub(crate) fn send(&mut self, message: &Value) {
        self.send_text(&message.to_string());
    }

    pub(crate) fn answer(&self) -> Value {
        self.answers.recv_timeout(LIMIT).unwrap()
    }

    pub(crate) fn ask(&mut self, message: &Value) -> Value {
        self.send(message);
        self.answer()
    }

    /// Closes stdin like a browser that is done. Everything the host has
    /// written to stderr.
    pub(crate) fn finish(mut self) -> String {
        drop(self.input.take());
        let status = self.child.wait().unwrap();
        let log = self.gone();
        assert!(status.success(), "{status}: {log}");
        log
    }

    /// After the host has ended, however it did.
    pub(crate) fn gone(mut self) -> String {
        let _ = self.child.wait();
        // Both end only when nobody holds the pipes any more, the app that
        // the host started included.
        let rest = self.output.join().unwrap();
        assert!(rest.is_empty(), "more than answers on stdout: {rest:?}");
        assert_eq!(self.answers.try_iter().count(), 0, "one answer too many");
        let log = self.log.join().unwrap();
        assert!(!log.contains(SECRET), "a secret is in the log: {log}");
        for line in log.lines() {
            assert!(line.starts_with("allmedia-native-host: "), "{log}");
        }
        log
    }
}

/// The first answer in `bytes`, if it is there as a whole.
fn take_frame(bytes: &mut Vec<u8>) -> Option<Value> {
    let length = u32::from_ne_bytes(bytes.get(..4)?.try_into().unwrap()) as usize;
    assert!(length <= 1024 * 1024, "{length} bytes is no answer");
    let answer = serde_json::from_slice(bytes.get(4..4 + length)?).unwrap();
    bytes.drain(..4 + length);
    let answer: Value = answer;
    assert!(answer["ok"].is_boolean() && answer.get("id").is_some());
    Some(answer)
}

/// Checks that `answer` is a failure with this code and a text for people.
#[track_caller]
pub(crate) fn assert_failed(answer: &Value, id: impl Into<Value>, code: &str) {
    assert_eq!(answer["id"], id.into(), "{answer}");
    assert_eq!(answer["ok"], json!(false), "{answer}");
    assert_eq!(answer["error"], json!(code), "{answer}");
    let message = answer["message"].as_str().unwrap();
    assert!(!message.is_empty() && !message.contains(SECRET), "{answer}");
}

/// Made up. The value has a line break where `end` has one.
pub(crate) fn cookies(id: i64, end: &str) -> Value {
    json!({"v": 1, "id": id, "type": "cookies", "site": "www.example.com",
    "from": {"browser": "edge", "version": "0.1.0"},
    "cookies": [{
        "name": "sid", "value": format!("s3cr3t{end}"), "domain": ".example.com",
        "hostOnly": false, "path": "/", "secure": true, "httpOnly": true,
        "session": false, "expirationDate": 1_999_999_999.25,
    }]})
}

pub(crate) fn add(id: i64) -> Value {
    json!({"v": 1, "id": id, "type": "add", "links": [{
        "url": "https://user:s3cr3t@files.example/s3cr3t-path/f.zip?sig=s3cr3t-query",
        "page_url": "https://page.example/s3cr3t-page?a=1",
        "page_title": "A title: s3cr3t \u{1f600}\n\"quoted\"",
        "file_name": "s3cr3t.zip",
        "headers": [
            {"name": "Referer", "value": "https://page.example/s3cr3t-page"},
            {"name": "Cookie", "value": "session=s3cr3t; b=\"1\""},
        ],
    }]})
}
