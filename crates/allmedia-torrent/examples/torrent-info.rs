//! Prints what a `.torrent` file or a magnet link says.
//!
//! ```text
//! cargo run -p allmedia-torrent --example torrent-info -- some.torrent
//! cargo run -p allmedia-torrent --example torrent-info -- "magnet:?xt=urn:btih:..."
//! ```
//!
//! The library does no I/O; reading the file is this program's job.

use std::error::Error;
use std::process::ExitCode;

use allmedia_torrent::{Magnet, Metainfo};

fn main() -> ExitCode {
    let Some(argument) = std::env::args().nth(1) else {
        eprintln!("usage: torrent-info <file.torrent | magnet link>");
        return ExitCode::from(2);
    };
    let is_magnet = argument
        .trim_start()
        .get(..7)
        .is_some_and(|start| start.eq_ignore_ascii_case("magnet:"));
    let result = if is_magnet {
        magnet(&argument)
    } else {
        torrent(&argument)
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

fn magnet(link: &str) -> Result<(), Box<dyn Error>> {
    let magnet: Magnet = link.parse()?;
    println!("magnet link");
    println!("  info-hash   {}", magnet.info_hash());
    if let Some(name) = magnet.name() {
        println!("  name        {name}");
    }
    if let Some(length) = magnet.length() {
        println!("  size        {length} bytes");
    }
    list("trackers", magnet.trackers());
    list("web seeds", magnet.web_seeds());
    list("peers", magnet.peers());
    if !magnet.other_parameters().is_empty() {
        println!("  other parameters");
        for (key, value) in magnet.other_parameters() {
            println!("    {key} = {value}");
        }
    }
    Ok(())
}

fn torrent(path: &str) -> Result<(), Box<dyn Error>> {
    let bytes = std::fs::read(path).map_err(|error| format!("{path}: {error}"))?;
    let torrent = Metainfo::from_bytes(&bytes).map_err(|error| format!("{path}: {error}"))?;
    let info = torrent.info();

    println!("torrent file");
    println!("  info-hash   {}", torrent.info_hash());
    println!("  name        {}", info.name());
    println!(
        "  size        {} bytes in {} file(s)",
        info.total_length(),
        info.files().len()
    );
    println!(
        "  pieces      {} of {} bytes",
        info.piece_count(),
        info.piece_length()
    );
    println!(
        "  private     {}",
        if info.is_private() { "yes" } else { "no" }
    );
    if let Some(seconds) = torrent.creation_date() {
        println!("  created     {seconds} (seconds since 1970)");
    }
    if let Some(program) = torrent.created_by() {
        println!("  created by  {program}");
    }
    if let Some(comment) = torrent.comment() {
        println!("  comment     {comment}");
    }

    let tiers = torrent.tracker_tiers();
    if !tiers.is_empty() {
        println!("  trackers");
        for (number, tier) in tiers.iter().enumerate() {
            for url in tier {
                println!("    tier {}  {url}", number + 1);
            }
        }
    }
    list("web seeds", torrent.web_seeds());

    println!("  files");
    for (index, file) in info.files().iter().enumerate() {
        // The path a download would write to, not the raw one from the file.
        // Padding is not written, so it has none.
        match info.safe_path(index) {
            Some(path) => println!("    {:>14}  {}", file.length(), path.display()),
            None => println!("    {:>14}  (padding)", file.length()),
        }
    }
    println!("  magnet      {}", torrent.magnet());
    Ok(())
}

fn list(title: &str, items: &[String]) {
    if !items.is_empty() {
        println!("  {title}");
        for item in items {
            println!("    {item}");
        }
    }
}
