//! Announces a torrent to its trackers, prints what comes back, and leaves
//! again.
//!
//! ```text
//! cargo run -p allmedia-torrent --example tracker-announce -- some.torrent
//! cargo run -p allmedia-torrent --example tracker-announce -- "magnet:?xt=urn:btih:..."
//! ```
//!
//! This talks to the trackers the torrent names. For a moment they count
//! this machine among the peers of the torrent.

use std::error::Error;
use std::process::ExitCode;
use std::time::Duration;

use allmedia_net::{Net, NetConfig};
use allmedia_torrent::tracker::{Announcer, Progress, Tiers};
use allmedia_torrent::{InfoHash, Magnet, Metainfo, PeerId};

/// The port the trackers are told. Nothing listens on it here.
const PORT: u16 = 6881;

#[tokio::main]
async fn main() -> ExitCode {
    let Some(argument) = std::env::args().nth(1) else {
        eprintln!("usage: tracker-announce <file.torrent | magnet link>");
        return ExitCode::from(2);
    };
    match run(&argument).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

async fn run(argument: &str) -> Result<(), Box<dyn Error>> {
    let (info_hash, tiers, left) = torrent(argument)?;
    let net = Net::new(&NetConfig::default())?;
    let mut announcer = Announcer::new(net, info_hash, PeerId::random()?, PORT, tiers)?;
    let progress = Progress {
        left,
        ..Progress::default()
    };

    let announced = announcer
        .announce(progress, Duration::from_secs(120))
        .await?;
    let reply = &announced.reply;
    let count = |count: Option<u32>| count.map_or("?".to_owned(), |count| count.to_string());
    println!("tracker      {}", announced.tracker);
    println!("seeds        {}", count(reply.complete));
    println!("downloading  {}", count(reply.incomplete));
    println!("next in      {} s", announcer.due_in().as_secs());
    if let Some(warning) = &reply.warning {
        println!("warning      {warning}");
    }
    println!("peers        {}", reply.peers.len());
    for peer in &reply.peers {
        println!("  {}", peer.address);
    }

    announcer.stop(progress, Duration::from_secs(10)).await?;
    Ok(())
}

/// The info-hash, the trackers and the number of bytes to download.
fn torrent(argument: &str) -> Result<(InfoHash, Tiers, u64), Box<dyn Error>> {
    if argument.starts_with("magnet:") {
        let magnet: Magnet = argument.parse()?;
        // Unknown until the metadata has come; it must only not be zero.
        let left = magnet.length().filter(|length| *length > 0).unwrap_or(1);
        let tiers = Tiers::shuffled([magnet.trackers()]);
        return Ok((magnet.info_hash(), tiers, left));
    }
    let bytes = std::fs::read(argument).map_err(|error| format!("{argument}: {error}"))?;
    let torrent = Metainfo::from_bytes(&bytes)?;
    let tiers = Tiers::shuffled(torrent.tracker_tiers());
    Ok((torrent.info_hash(), tiers, torrent.info().total_length()))
}
