use std::{
    fs::{self, DirBuilder, Permissions},
    io,
    os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
};

use tokio::net::{UnixListener, UnixStream};

use super::RETRY;
use crate::{
    ClientError, Error, FolderProblem,
    endpoint::{hash, io_error},
};

pub(crate) type ServerStream = UnixStream;

/// The most bytes in the path of a socket: the system's field less the zero
/// at its end.
const MAX_PATH: usize = if cfg!(any(target_os = "linux", target_os = "android")) {
    107
} else {
    103
};

const SOCKET: &str = "socket";

#[derive(Debug, Clone)]
pub(crate) struct Address {
    folder: PathBuf,
    /// The folder is one of our own under the system's temporary folder.
    temporary: bool,
}

impl Address {
    /// In `folder` if the path is short enough, else in a folder under `temp`
    /// named after `data`.
    pub(crate) fn new(data: &Path, folder: &Path, temp: &Path) -> Self {
        let fits = |folder: &Path| folder.join(SOCKET).as_os_str().len() <= MAX_PATH;
        if fits(folder) {
            return Self {
                folder: folder.to_owned(),
                temporary: false,
            };
        }
        let name = format!("allmedia-{}", hash(&[data.as_os_str().as_encoded_bytes()]));
        let mut folder = temp.join(&name);
        if !fits(&folder) {
            folder = Path::new("/tmp").join(&name);
        }
        Self {
            folder,
            temporary: true,
        }
    }

    pub(crate) fn socket(&self) -> PathBuf {
        self.folder.join(SOCKET)
    }

    /// Takes the socket away. Only for whoever holds the lock.
    pub(crate) fn remove(&self) {
        let _ = fs::remove_file(self.socket());
        if self.temporary {
            let _ = fs::remove_dir(&self.folder);
        }
    }
}

/// Makes `folder`, or makes sure that it is ours alone.
pub(crate) fn prepare(folder: &Path) -> Result<(), Error> {
    match DirBuilder::new().mode(0o700).create(folder) {
        Err(e) if e.kind() != io::ErrorKind::AlreadyExists => {
            return Err(io_error("make the folder for the socket")(e));
        }
        _ => {}
    }
    let mode = check(folder, me()?)?;
    if mode != 0o700 {
        fs::set_permissions(folder, Permissions::from_mode(0o700))
            .map_err(io_error("close the folder of the socket to others"))?;
    }
    Ok(())
}

/// The mode of `folder`, if it is a real folder that belongs to `user`. A
/// temporary folder is open to everybody, so somebody else may have put
/// something of theirs where ours should be.
fn check(folder: &Path, user: u32) -> Result<u32, Error> {
    let found = fs::symlink_metadata(folder).map_err(|e| match e.kind() {
        io::ErrorKind::NotFound => Error::NotRunning,
        _ => io_error("look at the folder of the socket")(e),
    })?;
    let problem = if found.is_symlink() {
        FolderProblem::Symlink
    } else if !found.is_dir() {
        FolderProblem::NotAFolder
    } else if found.uid() != user {
        FolderProblem::OtherOwner
    } else {
        return Ok(found.mode() & 0o777);
    };
    Err(Error::Folder {
        path: folder.to_owned(),
        problem,
    })
}

/// The user this process runs as. The standard library has no call for it,
/// but the system says who is at the other end of a socket, also when that is
/// this process.
fn me() -> Result<u32, Error> {
    let user = || UnixStream::pair()?.0.peer_cred().map(|peer| peer.uid());
    user().map_err(io_error("find out which user this is"))
}

/// Connects to the app. Waits while it has too many clients already.
pub(crate) async fn connect(address: &Address) -> Result<UnixStream, Error> {
    check(&address.folder, me()?)?;
    loop {
        match UnixStream::connect(address.socket()).await {
            Ok(stream) => return Ok(stream),
            Err(e) => match e.kind() {
                // What Linux says when the queue of the socket is full.
                io::ErrorKind::WouldBlock => tokio::time::sleep(RETRY).await,
                // No socket, or one that a crash left behind.
                io::ErrorKind::NotFound
                | io::ErrorKind::ConnectionRefused
                | io::ErrorKind::ConnectionReset => return Err(Error::NotRunning),
                _ => return Err(io_error("connect to the running app")(e)),
            },
        }
    }
}

#[derive(Debug)]
pub(crate) struct Acceptor {
    listener: UnixListener,
    user: u32,
}

impl Acceptor {
    /// Listens at `address`, in place of a socket that a crash left behind.
    /// Only for whoever holds the lock.
    pub(crate) async fn new(address: &Address) -> Result<Self, Error> {
        prepare(&address.folder)?;
        let socket = address.socket();
        match fs::remove_file(&socket) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => {
                return Err(io_error("remove an old socket")(e));
            }
            _ => {}
        }
        let listener = UnixListener::bind(&socket).map_err(io_error("open a socket"))?;
        // Until here only the folder keeps others out.
        fs::set_permissions(&socket, Permissions::from_mode(0o600))
            .map_err(io_error("close the socket to others"))?;
        Ok(Self {
            listener,
            user: me()?,
        })
    }

    /// The next client. Nothing is lost when the wait is given up.
    pub(crate) async fn accept(&mut self) -> io::Result<UnixStream> {
        self.listener.accept().await.map(|(stream, _)| stream)
    }

    /// What decides whether `stream` may be served.
    pub(crate) fn guard(&self) -> Guard {
        Guard { user: self.user }
    }
}

/// Folder and socket keep other users out already. This holds even if
/// somebody loosens them.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Guard {
    user: u32,
}

impl Guard {
    /// `false` if the client has left already.
    pub(crate) fn check(self, stream: &UnixStream) -> Result<bool, ClientError> {
        match stream.peer_cred() {
            Ok(peer) if peer.uid() == self.user => Ok(true),
            Ok(_) => Err(ClientError::OtherUser),
            // Only some systems remember who it was.
            Err(e) if e.kind() == io::ErrorKind::NotConnected => Ok(false),
            Err(e) => Err(ClientError::Io(e.kind())),
        }
    }
}
