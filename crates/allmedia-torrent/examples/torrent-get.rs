//! Downloads a torrent, and goes on giving it to others if asked to.
//!
//! ```text
//! cargo run --release -p allmedia-torrent --example torrent-get -- some.torrent Downloads
//! ```
//!
//! Further arguments:
//!
//! - `--peer <ip:port>` connects to this peer as well; can be repeated.
//! - `--listen <ip:port>` is where others can connect; any free port if it
//!   is left out.
//! - `--seed` keeps it running after the download, until Return is pressed.
//!
//! This talks to the trackers the torrent names and to the peers they know,
//! and gives them what it has downloaded. The state for the next start is
//! kept beside the files, in `.<info-hash>.resume`.

use std::error::Error;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;
use std::{fs, io};

use allmedia_net::{Net, NetConfig};
use allmedia_torrent::Metainfo;
use allmedia_torrent::session::{
    Session, SessionConfig, TorrentHandle, TorrentRequest, TorrentState,
};
use allmedia_torrent::storage::{DiskStorage, Selection};

const USAGE: &str = "usage: torrent-get <file.torrent> <folder> \
    [--peer <ip:port>]... [--listen <ip:port>] [--seed]";

struct Arguments {
    torrent: PathBuf,
    folder: PathBuf,
    peers: Vec<SocketAddr>,
    listen: Option<SocketAddr>,
    seed: bool,
}

#[tokio::main]
async fn main() -> ExitCode {
    let Some(arguments) = arguments(std::env::args().skip(1)) else {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    };
    match run(arguments).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

fn arguments(mut given: impl Iterator<Item = String>) -> Option<Arguments> {
    let mut places = Vec::new();
    let mut peers = Vec::new();
    let (mut listen, mut seed) = (None, false);
    while let Some(argument) = given.next() {
        match argument.as_str() {
            "--peer" => peers.push(given.next()?.parse().ok()?),
            "--listen" => listen = Some(given.next()?.parse().ok()?),
            "--seed" => seed = true,
            option if option.starts_with("--") => return None,
            _ => places.push(PathBuf::from(argument)),
        }
    }
    let [torrent, folder] = <[PathBuf; 2]>::try_from(places).ok()?;
    Some(Arguments {
        torrent,
        folder,
        peers,
        listen,
        seed,
    })
}

async fn run(arguments: Arguments) -> Result<(), Box<dyn Error>> {
    let bytes = read(&arguments.torrent)?;
    let metainfo = Metainfo::from_bytes(&bytes)?;
    let info = metainfo.info();
    println!(
        "{}: {} files, {}",
        info.name(),
        info.files().len(),
        size(info.total_length())
    );
    fs::create_dir_all(&arguments.folder)?;
    let state = format!(".{}.resume", info.info_hash());
    let state = arguments.folder.join(state);

    let mut config = SessionConfig::new(Net::new(&NetConfig::default())?);
    if let Some(listen) = arguments.listen {
        config.listen = listen;
    }
    let session = Session::start(config).await?;
    println!("listening on {}", session.local_addr());

    let storage = DiskStorage::open(&arguments.folder, info, Selection::all())?;
    let mut request = TorrentRequest::new(metainfo, storage);
    request.peers = arguments.peers;
    // Without it everything on the disk is checked.
    request.resume = fs::read(&state).unwrap_or_default();
    let torrent = session.add(request)?;

    let result = tokio::select! {
        result = torrent.downloaded() => result,
        () = report(&torrent) => Ok(()),
    };
    if result.is_ok() {
        print(&torrent);
        println!("done");
        if arguments.seed {
            println!("seeding; press Return to stop");
            tokio::select! {
                () = report(&torrent) => {}
                () = line() => {}
            }
        }
    }
    // Also after a failure: what has arrived need not come again.
    fs::write(&state, torrent.stop().await?)?;
    session.stop().await;
    Ok(result?)
}

fn read(path: &Path) -> Result<Vec<u8>, String> {
    fs::read(path).map_err(|error| format!("{}: {error}", path.display()))
}

/// Waits for Return, or for the end of the input.
async fn line() {
    // Not one of tokio's threads: the program would wait for it at the end.
    let (pressed, wait) = tokio::sync::oneshot::channel();
    std::thread::spawn(move || {
        let _ = io::stdin().read_line(&mut String::new());
        let _ = pressed.send(());
    });
    let _ = wait.await;
}

/// Prints a line every second.
async fn report(torrent: &TorrentHandle) {
    loop {
        tokio::time::sleep(Duration::from_secs(1)).await;
        print(torrent);
    }
}

fn print(torrent: &TorrentHandle) {
    let stats = torrent.stats();
    let state = match &stats.state {
        TorrentState::Checking { done, total } => format!("checking {done} of {total}"),
        TorrentState::Downloading => "downloading".to_owned(),
        TorrentState::Seeding => "seeding".to_owned(),
        other => format!("{other:?}"),
    };
    println!(
        "{state}: {} of {}, {}/s down, {}/s up, {} peers ({} with everything)",
        size(stats.bytes_have),
        size(stats.bytes_wanted),
        size(stats.down_speed),
        size(stats.up_speed),
        stats.peers,
        stats.seeds,
    );
}

fn size(bytes: u64) -> String {
    let mut size = bytes as f64;
    for unit in ["bytes", "KiB", "MiB", "GiB"] {
        if size < 1024.0 {
            let digits = usize::from(unit != "bytes");
            return format!("{size:.digits$} {unit}");
        }
        size /= 1024.0;
    }
    format!("{size:.1} TiB")
}
