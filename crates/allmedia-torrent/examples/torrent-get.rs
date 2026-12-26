//! Downloads a torrent, and goes on giving it to others if asked to.
//!
//! ```text
//! cargo run --release -p allmedia-torrent --example torrent-get -- some.torrent Downloads
//! cargo run --release -p allmedia-torrent --example torrent-get -- "magnet:?xt=..." Downloads
//! ```
//!
//! Further arguments:
//!
//! - `--file <number>` downloads this file and not the others; can be
//!   repeated. The files are counted from 1.
//! - `--peer <ip:port>` connects to this peer as well; can be repeated.
//! - `--listen <ip:port>` is where others can connect; any free port if it
//!   is left out.
//! - `--no-dht` finds peers by the trackers and the arguments only.
//! - `--seed` keeps it running after the download, until Return is pressed.
//!
//! This talks to the trackers the torrent names, to the DHT and to the peers
//! they know, and gives them what it has downloaded. What the next start can
//! use is kept beside the files: how far the download is in
//! `.<info-hash>.resume`, the details of a magnet link in
//! `.<info-hash>.torrent`, and the nodes of the DHT in `.dht.state`.

use std::error::Error;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;
use std::{fs, io};

use allmedia_net::{Net, NetConfig};
use allmedia_torrent::dht::WELL_KNOWN_BOOTSTRAP;
use allmedia_torrent::picker::Priority;
use allmedia_torrent::session::{
    DetailsSearch, Session, SessionConfig, TorrentHandle, TorrentRequest, TorrentState,
};
use allmedia_torrent::storage::{DiskStorage, Selection};
use allmedia_torrent::{Info, Magnet, Metainfo};

const USAGE: &str = "usage: torrent-get <file.torrent | magnet link> <folder> \
    [--file <number>]... [--peer <ip:port>]... [--listen <ip:port>] [--no-dht] [--seed]";

struct Arguments {
    torrent: String,
    folder: PathBuf,
    files: Vec<usize>,
    peers: Vec<SocketAddr>,
    listen: Option<SocketAddr>,
    dht: bool,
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
    let (mut files, mut peers) = (Vec::new(), Vec::new());
    let (mut listen, mut dht, mut seed) = (None, true, false);
    while let Some(argument) = given.next() {
        match argument.as_str() {
            "--file" => files.push(given.next()?.parse().ok()?),
            "--peer" => peers.push(given.next()?.parse().ok()?),
            "--listen" => listen = Some(given.next()?.parse().ok()?),
            "--no-dht" => dht = false,
            "--seed" => seed = true,
            option if option.starts_with("--") => return None,
            _ => places.push(argument),
        }
    }
    let [torrent, folder] = <[String; 2]>::try_from(places).ok()?;
    Some(Arguments {
        torrent,
        folder: folder.into(),
        files,
        peers,
        listen,
        dht,
        seed,
    })
}

async fn run(arguments: Arguments) -> Result<(), Box<dyn Error>> {
    let folder = &arguments.folder;
    fs::create_dir_all(folder)?;
    let nodes = folder.join(".dht.state");
    let mut config = SessionConfig::new(Net::new(&NetConfig::default())?);
    if let Some(listen) = arguments.listen {
        config.listen = listen;
    }
    if !arguments.dht {
        config.dht = None;
    }
    if let Some(dht) = &mut config.dht {
        dht.bootstrap = WELL_KNOWN_BOOTSTRAP.map(String::from).to_vec();
        dht.saved = fs::read(&nodes).ok();
    }
    let session = Session::start(config).await?;
    println!("listening on {}", session.local_addr());

    let result = get(&session, &arguments).await;
    if let Some(state) = session.stop().await.dht {
        fs::write(&nodes, state)?;
    }
    result
}

async fn get(session: &Session, arguments: &Arguments) -> Result<(), Box<dyn Error>> {
    let folder = &arguments.folder;
    let metainfo = if arguments.torrent.starts_with("magnet:") {
        let link = Magnet::parse(&arguments.torrent)?;
        let kept = folder.join(format!(".{}.torrent", link.info_hash()));
        match fs::read(&kept) {
            Ok(bytes) => Metainfo::from_bytes(&bytes)?,
            Err(_) => return get_link(session, arguments, link, &kept).await,
        }
    } else {
        Metainfo::from_bytes(&read(Path::new(&arguments.torrent))?)?
    };
    let info = metainfo.info();
    let files = wanted(info, &arguments.files)?;
    let state = resume_file(folder, info);
    let storage = DiskStorage::open(folder, info, Selection::all())?;
    let mut request = TorrentRequest::new(metainfo, storage);
    request.peers = arguments.peers.clone();
    request.files = files;
    // Without it everything on the disk is checked.
    request.resume = fs::read(&state).unwrap_or_default();
    download(&session.add(request)?, &state, arguments.seed).await
}

/// Gets the details from peers first, and keeps them for the next start.
async fn get_link(
    session: &Session,
    arguments: &Arguments,
    link: Magnet,
    kept: &Path,
) -> Result<(), Box<dyn Error>> {
    let mut request = TorrentRequest::magnet(link);
    request.peers = arguments.peers.clone();
    let torrent = session.add(request)?;
    let metainfo = tokio::select! {
        details = torrent.details() => details?,
        () = report(&torrent) => return Ok(()),
    };
    fs::write(kept, metainfo.to_bytes())?;
    let info = metainfo.info();
    let files = wanted(info, &arguments.files)?;
    let storage = DiskStorage::open(&arguments.folder, info, Selection::all())?;
    torrent.choose(storage, files).await?;
    let state = resume_file(&arguments.folder, info);
    download(&torrent, &state, arguments.seed).await
}

async fn download(torrent: &TorrentHandle, state: &Path, seed: bool) -> Result<(), Box<dyn Error>> {
    let result = tokio::select! {
        result = torrent.downloaded() => result,
        () = report(torrent) => Ok(()),
    };
    if result.is_ok() {
        print(torrent);
        for finder in torrent.trackers().await? {
            println!("{}: {:?}", finder.name, finder.state);
        }
        println!("done");
        if seed {
            println!("seeding; press Return to stop");
            tokio::select! {
                () = report(torrent) => {}
                () = line() => {}
            }
        }
    }
    // Also after a failure: what has arrived need not come again.
    fs::write(state, torrent.stop().await?)?;
    Ok(result?)
}

/// Prints what is in the torrent, and gives how much of it is wanted.
fn wanted(info: &Info, numbers: &[usize]) -> Result<Vec<Priority>, String> {
    let files = info.files();
    println!(
        "{}: {} files, {}",
        info.name(),
        files.len(),
        size(info.total_length())
    );
    if let Some(wrong) = numbers.iter().find(|at| !(1..=files.len()).contains(*at)) {
        return Err(format!("there is no file {wrong}"));
    }
    let mut wanted = Vec::new();
    for (number, file) in (1..).zip(files) {
        let is_wanted = numbers.is_empty() || numbers.contains(&number);
        wanted.push(if is_wanted {
            Priority::Normal
        } else {
            Priority::Skip
        });
        if number <= 20 {
            let mark = if is_wanted { '*' } else { ' ' };
            println!(
                "{mark} {number} {} ({})",
                file.path().join("/"),
                size(file.length())
            );
        }
    }
    Ok(wanted)
}

fn resume_file(folder: &Path, info: &Info) -> PathBuf {
    folder.join(format!(".{}.resume", info.info_hash()))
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
        TorrentState::GettingDetails(search) => {
            match search {
                DetailsSearch::NoPeers => println!("looking for peers"),
                DetailsSearch::PeersWithoutDetails { peers } => {
                    println!("{peers} peers, but none that says what is in the torrent");
                }
                DetailsSearch::Asking { peers, percent } => {
                    println!("getting the details from {peers} peers, {percent} %");
                }
                other => println!("{other:?}"),
            }
            return;
        }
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
