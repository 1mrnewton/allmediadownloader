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

    /// The one that [`Address::told`] gave.
    pub(crate) fn at(told: &str) -> Self {
        Self {
            folder: told.into(),
            temporary: true,
        }
    }

    /// For other processes, which may have another temporary folder. `None`
    /// if they find it without help, or if it can't be written as text.
    pub(crate) fn told(&self) -> Option<String> {
        let folder = self.folder.to_str().filter(|_| self.temporary)?;
        Some(folder.to_owned())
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

/// Makes sure, without changing anything, that `folder` is ours and that
/// nobody else can put something into it.
pub(crate) fn private(folder: &Path) -> Result<(), Error> {
    if check(folder, me()?)? & 0o022 == 0 {
        return Ok(());
    }
    Err(Error::Folder {
        path: folder.to_owned(),
        problem: FolderProblem::OpenToOthers,
    })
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
    private(&address.folder)?;
    let user = me()?;
    loop {
        match UnixStream::connect(address.socket()).await {
            Ok(stream) => return answered_by(user, stream),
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

/// `stream`, if a program of `user` is at the other end. The folder may have
/// been open to others for a while and have their socket in it.
fn answered_by(user: u32, stream: UnixStream) -> Result<UnixStream, Error> {
    match stream.peer_cred() {
        Ok(peer) if peer.uid() == user => Ok(stream),
        Ok(_) => Err(Error::OtherUser),
        // It hung up already.
        Err(e) if e.kind() == io::ErrorKind::NotConnected => Err(Error::NotRunning),
        Err(e) => Err(io_error("find out who answered")(e)),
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

#[cfg(test)]
mod tests {
    use std::os::unix::fs::symlink;

    use super::*;
    use crate::{Claim, Client, Endpoint, Reply, Request, claim};

    /// A folder that goes with the test.
    struct Folder(PathBuf);

    impl Folder {
        fn new(name: &str) -> Self {
            let name = format!("amd-ipc-{name}-{}", std::process::id());
            let path = std::env::temp_dir().join(name);
            fs::create_dir_all(&path).unwrap();
            Self(path.canonicalize().unwrap())
        }

        /// A data folder in it whose socket would have too long a path.
        fn deep(&self) -> PathBuf {
            self.0.join("a".repeat(120)).join("data")
        }

        fn deep_endpoint(&self) -> Endpoint {
            Endpoint::new(&self.deep()).unwrap()
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn mode(path: &Path) -> u32 {
        fs::symlink_metadata(path).unwrap().mode() & 0o777
    }

    fn problem<T>(result: Result<T, Error>) -> FolderProblem {
        match result {
            Err(Error::Folder { problem, .. }) => problem,
            Err(other) => panic!("{other:?}"),
            Ok(_) => panic!("the folder was taken"),
        }
    }

    #[tokio::test]
    async fn only_the_user_may_use_the_socket() {
        let folder = Folder::new("modes");
        let endpoint = Endpoint::new(&folder.0).unwrap();
        let _claim = claim(&endpoint).await.unwrap();
        assert!(!endpoint.address().temporary);
        assert_eq!(endpoint.address().folder, folder.0.join("ipc"));
        assert_eq!(mode(&folder.0.join("ipc")), 0o700);
        assert_eq!(mode(&folder.0.join("ipc").join("socket")), 0o600);
        assert_eq!(mode(&folder.0.join("ipc").join("lock")), 0o600);
        assert_eq!(mode(&folder.0.join("ipc").join("app")), 0o600);
    }

    #[tokio::test]
    async fn a_folder_that_was_open_to_others_is_closed() {
        let folder = Folder::new("loose");
        let ours = folder.0.join("ipc");
        fs::create_dir(&ours).unwrap();
        fs::set_permissions(&ours, Permissions::from_mode(0o777)).unwrap();
        let _claim = claim(&Endpoint::new(&folder.0).unwrap()).await.unwrap();
        assert_eq!(mode(&ours), 0o700);
    }

    #[tokio::test]
    async fn a_long_path_gets_a_private_folder_elsewhere() {
        let folder = Folder::new("long");
        let endpoint = folder.deep_endpoint();
        let place = endpoint.address().folder.clone();
        assert!(endpoint.address().temporary);
        assert!(!place.starts_with(&folder.0));

        let Claim::Primary(listener) = claim(&endpoint).await.unwrap() else {
            panic!("nobody else is the app");
        };
        assert_eq!(mode(&place), 0o700);
        assert_eq!(mode(&endpoint.address().socket()), 0o600);
        // The lock does not move with it.
        assert!(folder.deep().join("ipc").join("lock").exists());
        assert!(matches!(
            claim(&folder.deep_endpoint()).await.unwrap(),
            Claim::Secondary(_)
        ));
        let limit = std::time::Duration::from_secs(20);
        let reply = Client::new(&endpoint).send(&Request::Ping, limit).await;
        assert_eq!(reply.unwrap(), Reply::Accepted);
        listener.close().await;
        assert!(!place.exists());
    }

    #[test]
    fn a_long_temporary_folder_does_not_help() {
        let long = Path::new("/x").join("b".repeat(120));
        let address = Address::new(&long, &long.join("ipc"), &long);
        assert_eq!(address.folder.parent(), Some(Path::new("/tmp")));
        assert!(address.socket().as_os_str().len() <= MAX_PATH);
    }

    #[test]
    fn the_longest_path_that_fits_is_used() {
        // `/`, the name, `/socket`.
        let fits = PathBuf::from(format!("/{}", "a".repeat(MAX_PATH - 8)));
        let temp = Path::new("/tmp");
        assert!(!Address::new(&fits, &fits, temp).temporary);
        std::os::unix::net::SocketAddr::from_pathname(fits.join(SOCKET)).unwrap();
        let over = PathBuf::from(format!("{}a", fits.display()));
        assert!(Address::new(&over, &over, temp).temporary);
        assert!(std::os::unix::net::SocketAddr::from_pathname(over.join(SOCKET)).is_err());
    }

    #[tokio::test]
    async fn a_symlink_or_a_file_in_place_of_the_folder_is_refused() {
        let folder = Folder::new("planted");
        let endpoint = folder.deep_endpoint();
        let place = endpoint.address().folder.clone();
        let elsewhere = folder.0.join("elsewhere");
        fs::create_dir(&elsewhere).unwrap();
        let limit = std::time::Duration::from_secs(20);

        symlink(&elsewhere, &place).unwrap();
        assert_eq!(problem(claim(&endpoint).await), FolderProblem::Symlink);
        // A client does not hand its cookies over there, either.
        let sent = Client::new(&endpoint).send(&Request::Ping, limit).await;
        assert_eq!(problem(sent), FolderProblem::Symlink);
        assert_eq!(fs::read_dir(&elsewhere).unwrap().count(), 0);

        fs::remove_file(&place).unwrap();
        fs::write(&place, "").unwrap();
        assert_eq!(problem(claim(&endpoint).await), FolderProblem::NotAFolder);

        // A failed claim does not keep the lock.
        fs::remove_file(&place).unwrap();
        assert!(claim(&endpoint).await.is_ok());
    }

    #[tokio::test]
    async fn a_folder_of_another_user_is_refused() {
        // The system's own, which this process does not own unless it runs
        // as root; and ours, seen by somebody else.
        let root = 0;
        let user = me().unwrap();
        if user != root {
            assert_eq!(
                problem(check(Path::new("/usr"), user)),
                FolderProblem::OtherOwner
            );
            assert_eq!(
                problem(prepare(Path::new("/usr"))),
                FolderProblem::OtherOwner
            );
        }
        let folder = Folder::new("owner");
        assert!(check(&folder.0, user).is_ok());
        assert_eq!(
            problem(check(&folder.0, user + 1)),
            FolderProblem::OtherOwner
        );
    }

    #[tokio::test]
    async fn an_app_of_another_user_is_not_asked() {
        let user = me().unwrap();
        let (ours, _theirs) = UnixStream::pair().unwrap();
        assert!(answered_by(user, ours).is_ok());
        let (ours, _theirs) = UnixStream::pair().unwrap();
        let other = answered_by(user + 1, ours);
        assert!(matches!(other, Err(Error::OtherUser)), "{other:?}");
    }

    #[tokio::test]
    async fn a_client_does_not_use_a_folder_that_others_can_change() {
        let limit = std::time::Duration::from_secs(20);
        for deep in [false, true] {
            let folder = Folder::new(if deep { "open-deep" } else { "open" });
            let endpoint = if deep {
                folder.deep_endpoint()
            } else {
                Endpoint::new(&folder.0).unwrap()
            };
            let _app = claim(&endpoint).await.unwrap();
            let client = Client::new(&endpoint);
            for place in [endpoint.folder(), &endpoint.address().folder] {
                for loose in [0o777, 0o720, 0o702] {
                    fs::set_permissions(place, Permissions::from_mode(loose)).unwrap();
                    let sent = client.send(&Request::Ping, limit).await;
                    assert_eq!(problem(sent), FolderProblem::OpenToOthers, "{loose:o}");
                }
                fs::set_permissions(place, Permissions::from_mode(0o700)).unwrap();
            }
            let sent = client.send(&Request::Ping, limit).await;
            assert_eq!(sent.unwrap(), Reply::Accepted);
        }
    }

    #[tokio::test]
    async fn a_client_of_another_user_is_not_served() {
        let (ours, _theirs) = UnixStream::pair().unwrap();
        let user = me().unwrap();
        assert_eq!(Guard { user }.check(&ours), Ok(true));
        let other = Guard { user: user + 1 };
        assert_eq!(other.check(&ours), Err(ClientError::OtherUser));
    }
}
