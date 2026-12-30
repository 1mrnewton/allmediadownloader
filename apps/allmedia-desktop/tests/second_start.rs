//! The app is started a second time while another one runs. The other one is
//! this test, so no window opens: a second start ends, or is ended, before
//! it would.
#![allow(clippy::unwrap_used)]

use std::{
    env, fs,
    io::{BufRead, BufReader},
    path::PathBuf,
    process::{self, Child, Command, ExitStatus, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

use allmedia_ipc::{Claim, Endpoint, Event, Link, Listener, Request, claim};
use tokio::time::timeout;

/// Long enough for anything that is going to happen. A second start takes
/// some hundredths of a second, but the system may look into a program for
/// seconds before it runs it for the first time.
const LIMIT: Duration = Duration::from_secs(60);

/// Folders for one test, deleted when it passes.
struct Folders(PathBuf);

impl Folders {
    fn new(name: &str) -> Self {
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
            .join(format!("amd-{name}-{}", process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("data")).unwrap();
        fs::create_dir_all(dir.join("elsewhere")).unwrap();
        Self(dir)
    }

    fn data(&self) -> PathBuf {
        self.0.join("data")
    }

    async fn app(&self) -> Listener {
        match claim(&Endpoint::new(&self.data()).unwrap()).await.unwrap() {
            Claim::Primary(listener) => listener,
            Claim::Secondary(_) => panic!("another app runs"),
        }
    }

    fn start(&self, args: &[&str]) -> SecondStart {
        let child = Command::new(env!("CARGO_BIN_EXE_allmedia"))
            .args(args)
            .current_dir(self.0.join("elsewhere"))
            .env("ALLMEDIA_DATA_DIR", self.data())
            .env("ALLMEDIA_DOWNLOAD_DIR", self.0.join("downloads"))
            .stdin(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        SecondStart(child)
    }
}

impl Drop for Folders {
    fn drop(&mut self) {
        if !thread::panicking() {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
}

/// Killed with the test: one that goes wrong may have opened a window.
struct SecondStart(Child);

impl SecondStart {
    fn ended(&mut self) -> ExitStatus {
        let until = Instant::now() + LIMIT;
        loop {
            if let Some(status) = self.0.try_wait().unwrap() {
                return status;
            }
            assert!(Instant::now() < until, "the second start goes on");
            thread::sleep(Duration::from_millis(5));
        }
    }

    /// The first line for the terminal. The window that says the same comes
    /// after it, and the test does not wait for that one.
    fn said(mut self) -> String {
        let mut errors = BufReader::new(self.0.stderr.take().unwrap());
        let (line, said) = mpsc::channel();
        thread::spawn(move || {
            let mut text = String::new();
            let _ = errors.read_line(&mut text);
            let _ = line.send(text);
        });
        let said = said.recv_timeout(LIMIT).unwrap();
        said.trim_end().to_owned()
    }
}

impl Drop for SecondStart {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

async fn accept(app: &mut Listener) -> Request {
    match timeout(LIMIT, app.next()).await.unwrap() {
        Some(Event::Request { request, answer }) => {
            assert!(answer.accept());
            request
        }
        other => panic!("{other:?}"),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn it_hands_over_its_links_and_ends() {
    let folders = Folders::new("links");
    let mut app = folders.app().await;
    let mut second = folders.start(&["https://a.example/f.zip", "b.torrent"]);

    // The folder as the system names it: the temporary one can be a link.
    let elsewhere = folders.0.canonicalize().unwrap().join("elsewhere");
    let Request::Add { links } = accept(&mut app).await else {
        panic!("no links");
    };
    let torrent = elsewhere.join("b.torrent").display().to_string();
    let expected = ["https://a.example/f.zip", &torrent].map(Link::new);
    assert_eq!(links, expected);
    assert_eq!(accept(&mut app).await, Request::Show);
    assert!(second.ended().success());

    // The log, the crash reports and the download list are the running app's.
    // A run that has not begun can't end badly, so the next start finds nothing.
    let made: Vec<_> = fs::read_dir(folders.data())
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(made, ["ipc"]);
    assert!(!folders.0.join("downloads").exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn without_links_it_asks_for_the_window() {
    let folders = Folders::new("show");
    let mut app = folders.app().await;
    let mut second = folders.start(&[]);
    assert_eq!(accept(&mut app).await, Request::Show);
    assert!(second.ended().success());
}

#[tokio::test(flavor = "multi_thread")]
async fn links_that_were_taken_are_not_sent_again() {
    let folders = Folders::new("once");
    let mut app = folders.app().await;
    let second = folders.start(&["https://a.example/f.zip"]);
    assert!(matches!(accept(&mut app).await, Request::Add { .. }));
    // The app ends before it has shown its window. The links are in its list,
    // so the user is told that much, and the second start is done with them.
    app.close().await;
    assert_eq!(
        second.said(),
        "The link was added. The running app didn’t show its window. \
         Start it again to see it in the list."
    );
}
