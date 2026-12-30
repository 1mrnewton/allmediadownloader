//! The side that asks.

use std::time::Duration;

use tokio::io::{AsyncRead, AsyncWrite};
use tokio::time::{sleep, timeout};

use crate::{
    Endpoint, Error, Extension, Reply, Request, VERSION, extension::Signed, frame, lock::Lock,
    message::Hello, note::Note, sys,
};

/// Hands requests to the app that is running. Every request makes its own
/// connection, so a client can be kept for as long as one likes.
#[derive(Debug, Clone)]
pub struct Client {
    endpoint: Endpoint,
}

impl Client {
    /// A client for a process that never is the app itself, like the
    /// browser's native host. Connects to nothing yet.
    pub fn new(endpoint: &Endpoint) -> Self {
        Self {
            endpoint: endpoint.clone(),
        }
    }

    /// Sends `request` and waits for the answer, for at most `limit` in all.
    ///
    /// With every error but [`Error::NoReply`] the app did not get the
    /// request.
    pub async fn send(&self, request: &Request, limit: Duration) -> Result<Reply, Error> {
        self.send_from(None, request, limit).await
    }

    /// As [`Client::send`], for the browser extension `from`. The app hears of
    /// it as [`Event::Heard`](crate::Event::Heard).
    pub async fn send_from(
        &self,
        from: Option<&Extension>,
        request: &Request,
        limit: Duration,
    ) -> Result<Reply, Error> {
        request.check().map_err(Error::Request)?;
        let request = frame::encode(&Signed { request, from }).map_err(Error::Request)?;
        let mut sent = false;
        timeout(limit, self.exchange(&request, &mut sent))
            .await
            .unwrap_or(Err(Error::Unresponsive))
            .map_err(|e| if sent { Error::NoReply } else { e })
    }

    async fn exchange(&self, request: &[u8], sent: &mut bool) -> Result<Reply, Error> {
        let mut stream = loop {
            match greeted(&self.endpoint).await {
                // An app that is just starting holds the lock a moment before
                // it listens.
                Err(Error::NotRunning) if Lock::is_held(&self.endpoint.lock_path()) => {
                    sleep(sys::RETRY).await;
                }
                other => break other?,
            }
        };
        *sent = true;
        // From here on the caller hears `NoReply` whatever goes wrong.
        frame::write(&mut stream, request)
            .await
            .map_err(|_| Error::NoReply)?;
        match frame::read(&mut stream).await {
            Ok(Some(reply)) => frame::decode(&reply).map_err(|_| Error::NoReply),
            _ => Err(Error::NoReply),
        }
    }
}

/// A connection to the app, after both sides have said what they speak and
/// the app has shown that it is the one that left the note.
pub(crate) async fn greeted(
    endpoint: &Endpoint,
) -> Result<impl AsyncRead + AsyncWrite + Unpin + use<>, Error> {
    sys::private(endpoint.folder())?;
    let note = Note::read(&endpoint.note_path())?.ok_or(Error::NotRunning)?;
    let mut stream = sys::connect(&note.address(endpoint)).await?;
    let hello = frame::encode(&Hello::ours()).map_err(Error::Request)?;
    // An app that is about to quit closes the connection at any point.
    frame::write(&mut stream, &hello)
        .await
        .map_err(|_| Error::NotRunning)?;
    let reply = match frame::read(&mut stream).await {
        Ok(Some(reply)) => reply,
        Ok(None) | Err(frame::FrameError::CutOff | frame::FrameError::Io(_)) => {
            return Err(Error::NotRunning);
        }
        Err(frame::FrameError::TooLong(_)) => return Err(Error::Protocol),
    };
    match frame::decode::<Hello>(&reply) {
        Ok(hello) if !hello.is_ours() => Err(Error::Protocol),
        Ok(hello) if hello.version != VERSION => Err(Error::Version {
            ours: VERSION,
            theirs: hello.version,
        }),
        // Somebody else took the name, or the app was started again since the
        // note was read.
        Ok(hello) if hello.token != Some(note.token) => Err(Error::NotRunning),
        Ok(_) => Ok(stream),
        Err(_) => Err(Error::Protocol),
    }
}
