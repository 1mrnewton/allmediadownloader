//! Looks for the peers of a torrent in the public DHT and prints them. It
//! announces nothing.
//!
//! ```text
//! cargo run -p allmedia-torrent --example dht-peers -- <info-hash | magnet link>
//! cargo run -p allmedia-torrent --example dht-peers -- <info-hash> host:port ...
//! ```
//!
//! It joins by the well-known bootstrap nodes, or by those that are named.
//! Nothing is saved.

#[cfg(not(feature = "net"))]
fn main() {}

#[cfg(feature = "net")]
#[tokio::main]
async fn main() -> std::process::ExitCode {
    use std::process::ExitCode;

    let mut arguments = std::env::args().skip(1);
    let Some(torrent) = arguments.next() else {
        eprintln!("usage: dht-peers <info-hash | magnet link> [host:port ...]");
        return ExitCode::from(2);
    };
    match net::run(&torrent, arguments.collect()).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(feature = "net")]
mod net {
    use std::error::Error;
    use std::time::Instant;

    use allmedia_torrent::dht::{Dht, DhtConfig, WELL_KNOWN_BOOTSTRAP};
    use allmedia_torrent::{InfoHash, Magnet};

    pub(super) async fn run(torrent: &str, nodes: Vec<String>) -> Result<(), Box<dyn Error>> {
        let info_hash = if torrent.starts_with("magnet:") {
            torrent.parse::<Magnet>()?.info_hash()
        } else {
            torrent.parse::<InfoHash>()?
        };
        let mut config = DhtConfig::default();
        config.bootstrap = if nodes.is_empty() {
            WELL_KNOWN_BOOTSTRAP.map(String::from).to_vec()
        } else {
            nodes
        };
        let started = Instant::now();
        let dht = Dht::start(config).await?;
        let mut search = dht.peers(info_hash).await?;
        while let Some(peer) = search.next().await {
            println!("{peer}");
        }
        let report = search.finish().await?;
        let stats = dht.stats().await?;
        eprintln!(
            "{} peers, {} queries, {} answers, {:.1} s",
            report.peers,
            report.queries,
            report.answers,
            started.elapsed().as_secs_f32()
        );
        eprintln!(
            "in all {} queries sent, {} answered, {} nodes known",
            stats.queries_sent, stats.replies_received, stats.nodes
        );
        dht.stop().await?;
        Ok(())
    }
}
