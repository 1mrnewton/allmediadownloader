//! Which process is the app.

use std::time::Duration;

use tokio::time::{sleep, timeout};

use crate::{Client, Endpoint, Error, Listener, client::greeted, lock::Lock, sys};

/// How long a second process waits for the first one to answer. The first
/// may be just starting, or just quitting.
const CLAIM_LIMIT: Duration = Duration::from_secs(5);

/// What a process is to the app of its data folder.
#[derive(Debug)]
pub enum Claim {
    /// This process is the app. It is so until the listener is closed or
    /// dropped.
    Primary(Listener),
    /// Another process is the app, and it answers.
    Secondary(Client),
}

/// Makes this process the app of `endpoint`, or finds the one that is.
///
/// The operating system's lock on a file decides, never a socket that is
/// there: an app that crashed leaves its socket behind, and the next one
/// starts at once.
///
/// Fails if the app runs but does not answer within a few seconds
/// ([`Error::Unresponsive`]) or is of a build that speaks another version
/// ([`Error::Version`]). Call it inside a tokio runtime, which then serves
/// the clients.
pub async fn claim(endpoint: &Endpoint) -> Result<Claim, Error> {
    timeout(CLAIM_LIMIT, decide(endpoint))
        .await
        .unwrap_or(Err(Error::Unresponsive))
}

async fn decide(endpoint: &Endpoint) -> Result<Claim, Error> {
    sys::prepare(endpoint.folder())?;
    loop {
        if let Some(lock) = Lock::take(&endpoint.lock_path())? {
            return Listener::start(endpoint, lock).await.map(Claim::Primary);
        }
        match greeted(endpoint).await {
            Ok(_) => return Ok(Claim::Secondary(Client::new(endpoint))),
            // It holds the lock and does not listen: not yet, or no more. In
            // the second case the lock is about to be free.
            Err(Error::NotRunning) => sleep(sys::RETRY).await,
            Err(e) => return Err(e),
        }
    }
}
