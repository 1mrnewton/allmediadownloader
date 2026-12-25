//! Fetches an HLS stream's pieces into a folder.
//!
//! ```text
//! cargo run -p allmedia-stream --example hls-get -- <playlist link> <folder>
//! ```
//!
//! Given a master playlist, it lists the variants and takes the one with
//! the highest bandwidth. Run it again with the same folder after it was
//! stopped and it carries on where it was. The pieces are not joined: this
//! crate does not mux.
//!
//! To try it without a real site, `hls-serve` in this folder serves a small
//! made-up stream on this machine.

use std::{io::Write, path::Path, process::ExitCode};

use allmedia_net::{Net, NetConfig};
use allmedia_stream::{
    FetchOptions, Limits, MasterPlan, Plan, ProgressFn, StreamRequest, Url, fetch, plan,
};

#[tokio::main]
async fn main() -> ExitCode {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let [link, folder] = arguments.as_slice() else {
        eprintln!("usage: hls-get <playlist link> <folder>");
        return ExitCode::from(2);
    };
    match run(link, Path::new(folder)).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("hls-get: {message}");
            ExitCode::FAILURE
        }
    }
}

async fn run(link: &str, folder: &Path) -> Result<(), String> {
    let url = Url::parse(link).map_err(|error| format!("{link}: {error}"))?;
    let net = Net::new(&NetConfig::default()).map_err(|error| error.to_string())?;
    let limits = Limits::default();

    let planned = plan(&net, &StreamRequest::new(url), &limits)
        .await
        .map_err(|error| error.to_string())?;
    let media = match planned {
        Plan::Media(media) => media.url,
        Plan::Master(master) => pick(&master)?,
    };

    let options = FetchOptions {
        limits,
        progress: Some(ProgressFn::new(|progress| {
            eprint!(
                "\r{} of {} pieces, {} bytes",
                progress.pieces_done, progress.pieces_total, progress.bytes
            );
            let _ = std::io::stderr().flush();
        })),
        ..FetchOptions::default()
    };
    let fetched = fetch(&net, &StreamRequest::new(media), folder, &options).await;
    eprintln!();
    let fetched = fetched.map_err(|error| {
        if error.is_expired() {
            format!("{error}; run the command again for fresh links")
        } else {
            error.to_string()
        }
    })?;

    println!(
        "{} segments, {:?}, {:.1} s, {} bytes",
        fetched.segments.len(),
        fetched.container,
        fetched.duration.as_secs_f64(),
        fetched.bytes
    );
    if let Some(init) = &fetched.init {
        println!("initialization section: {}", init.display());
    }
    if let (Some(first), Some(last)) = (fetched.segments.first(), fetched.segments.last()) {
        println!("first segment: {}", first.display());
        println!("last segment:  {}", last.display());
    }
    for index in &fetched.discontinuities {
        println!("discontinuity before segment {index}");
    }
    Ok(())
}

/// Lists the variants of a master playlist and returns the link of the one
/// with the highest bandwidth.
fn pick(master: &MasterPlan) -> Result<Url, String> {
    println!("master playlist, {} variants:", master.variants.len());
    for variant in &master.variants {
        let size = variant.resolution.map_or_else(
            || "audio only".to_owned(),
            |size| format!("{}x{}", size.width, size.height),
        );
        let rate = variant
            .bandwidth
            .map_or_else(String::new, |bits| format!(", {} kbit/s", bits / 1000));
        println!("  {size}{rate}, {}", variant.codecs.join(" + "));
    }
    let best = master
        .variants
        .iter()
        .max_by_key(|variant| variant.bandwidth.unwrap_or(0))
        .ok_or("the master playlist lists no variant")?;

    // Audio that is a stream of its own is not in the variant's segments.
    let separate = master
        .audio
        .iter()
        .filter(|track| Some(&track.group) == best.audio_group.as_ref())
        .filter_map(|track| track.url.as_ref());
    for link in separate {
        println!("audio is a separate stream, fetch it the same way: {link}");
    }
    println!("fetching {}", best.url);
    Ok(best.url.clone())
}
