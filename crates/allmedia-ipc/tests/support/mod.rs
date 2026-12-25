//! Shared by the test files; not every file uses all of it.
#![allow(dead_code, clippy::unwrap_used)]

use std::{
    fs,
    path::{Path, PathBuf},
    process,
    sync::atomic::{AtomicU32, Ordering},
    time::Duration,
};

use allmedia_ipc::{Claim, Client, Endpoint, Event, Listener, Reply, Request, claim};

/// Long enough for a busy machine.
pub(crate) const LIMIT: Duration = Duration::from_secs(20);

/// A folder that goes with the test.
pub(crate) struct Folder(PathBuf);

impl Folder {
    pub(crate) fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let number = NEXT.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("amd-ipc-{}-{number}", process::id()));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    pub(crate) fn path(&self) -> &Path {
        &self.0
    }

    pub(crate) fn endpoint(&self) -> Endpoint {
        Endpoint::new(&self.0).unwrap()
    }

    /// Where the socket is as long as the path is short.
    pub(crate) fn socket(&self) -> PathBuf {
        self.0.join("ipc").join("socket")
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

pub(crate) async fn primary(endpoint: &Endpoint) -> Listener {
    match claim(endpoint).await.unwrap() {
        Claim::Primary(listener) => listener,
        Claim::Secondary(_) => panic!("another process is the app"),
    }
}

pub(crate) async fn secondary(endpoint: &Endpoint) -> Client {
    match claim(endpoint).await.unwrap() {
        Claim::Primary(_) => panic!("there was no app yet"),
        Claim::Secondary(client) => client,
    }
}

/// Accepts whatever comes and forgets it.
pub(crate) fn accept_all(mut listener: Listener) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        while let Some(event) = listener.next().await {
            if let Event::Request { answer, .. } = event {
                answer.accept();
            }
        }
    })
}

pub(crate) async fn send(client: &Client, request: &Request) -> Reply {
    client.send(request, LIMIT).await.unwrap()
}
