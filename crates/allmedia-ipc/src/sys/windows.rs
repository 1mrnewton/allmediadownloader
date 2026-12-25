use std::{
    env, fs, io,
    path::Path,
    time::{Duration, Instant},
};

use tokio::net::windows::named_pipe::{
    ClientOptions, NamedPipeClient, NamedPipeServer, ServerOptions,
};

use super::RETRY;
use crate::{
    ClientError, Error,
    endpoint::{hash, io_error},
};

pub(crate) type ServerStream = NamedPipeServer;

/// `ERROR_PIPE_BUSY`: the pipe is there, and all its instances are in use.
const PIPE_BUSY: i32 = 231;

/// How long the pipe of a listener that was just dropped may take to go.
const LEFTOVER: Duration = Duration::from_secs(2);

#[derive(Debug, Clone)]
pub(crate) struct Address {
    name: String,
}

impl Address {
    pub(crate) fn new(data: &Path, _folder: &Path, _temp: &Path) -> Self {
        let var = |name| env::var_os(name).unwrap_or_default();
        let hash = hash(&[
            data.as_os_str().as_encoded_bytes(),
            var("USERDOMAIN").as_encoded_bytes(),
            var("USERNAME").as_encoded_bytes(),
        ]);
        Self {
            name: format!(r"\\.\pipe\allmedia-{hash}"),
        }
    }

    /// The one that [`Address::told`] gave.
    pub(crate) fn at(told: &str) -> Self {
        Self {
            name: told.to_owned(),
        }
    }

    /// For other processes, which may have another environment.
    pub(crate) fn told(&self) -> Option<String> {
        Some(self.name.clone())
    }

    /// A pipe goes with the last handle to it.
    pub(crate) fn remove(&self) {}
}

/// Makes `folder`. It has the rights of the data folder it is in.
pub(crate) fn prepare(folder: &Path) -> Result<(), Error> {
    fs::create_dir_all(folder).map_err(io_error("make the folder for the lock"))
}

/// Who may use `folder` can't be asked without a crate for it. The README
/// says what follows from that.
pub(crate) fn private(_folder: &Path) -> Result<(), Error> {
    Ok(())
}

/// Connects to the app. Waits while it has too many clients already.
pub(crate) async fn connect(address: &Address) -> Result<NamedPipeClient, Error> {
    loop {
        // By default the server is told who we are and can't act as us.
        match ClientOptions::new().open(&address.name) {
            Ok(stream) => return Ok(stream),
            Err(e) if e.raw_os_error() == Some(PIPE_BUSY) => tokio::time::sleep(RETRY).await,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Err(Error::NotRunning),
            Err(e) => return Err(io_error("connect to the running app")(e)),
        }
    }
}

/// The pipe always has one instance that waits for a client, so its name is
/// never free for somebody else to take.
#[derive(Debug)]
pub(crate) struct Acceptor {
    name: String,
    waiting: NamedPipeServer,
}

impl Acceptor {
    /// Only for whoever holds the lock.
    pub(crate) async fn new(address: &Address) -> Result<Self, Error> {
        let started = Instant::now();
        loop {
            // Fails if anybody has a pipe of this name.
            match options().first_pipe_instance(true).create(&address.name) {
                Ok(waiting) => {
                    return Ok(Self {
                        name: address.name.clone(),
                        waiting,
                    });
                }
                Err(e)
                    if e.kind() == io::ErrorKind::PermissionDenied
                        && started.elapsed() < LEFTOVER =>
                {
                    tokio::time::sleep(RETRY).await;
                }
                Err(e) => return Err(io_error("open a pipe")(e)),
            }
        }
    }

    /// The next client. Nothing is lost when the wait is given up.
    pub(crate) async fn accept(&mut self) -> io::Result<NamedPipeServer> {
        if let Err(e) = self.waiting.connect().await {
            // The client left already. Makes the instance usable again.
            let _ = self.waiting.disconnect();
            return Err(e);
        }
        // If this fails, the client stays where it is and the next call
        // finds it again.
        let next = options().create(&self.name)?;
        Ok(std::mem::replace(&mut self.waiting, next))
    }

    pub(crate) fn guard(&self) -> Guard {
        Guard
    }
}

/// The rights a pipe has by default let other users open it for reading only.
/// Such a client can't ask anything, and nothing is written to one that has
/// not greeted.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Guard;

impl Guard {
    pub(crate) fn check(self, _stream: &NamedPipeServer) -> Result<bool, ClientError> {
        Ok(true)
    }
}

fn options() -> ServerOptions {
    let mut options = ServerOptions::new();
    options.reject_remote_clients(true);
    options
}
