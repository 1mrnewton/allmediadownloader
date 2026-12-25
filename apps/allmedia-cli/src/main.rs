//! `amd`, the All Media Downloader command-line tool.
//!
//! `amd get` runs a core of its own (`allmedia-core`), the same one as in
//! the desktop app, so both treat a link the same way. `amd info` asks the
//! extractors directly.

mod args;
mod dest;
mod get;
mod headers;
mod info;
mod paths;
mod ui;

use std::{io::Write, process::ExitCode};

use allmedia_net::Url;
use args::Command;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

fn main() -> ExitCode {
    let command = match args::parse(std::env::args().skip(1)) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("error: {e}\n\nRun `amd --help` for usage.");
            return ExitCode::from(2);
        }
    };
    let result = match command {
        Command::Help => print(&format!("{}\n", args::USAGE)),
        Command::Version => print(&format!("amd {}\n", env!("CARGO_PKG_VERSION"))),
        Command::Info { url } => run(async { print(&info::info(&url).await?) }),
        Command::Get(g) => run(get::get(g)),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}

/// Runs one command on a tokio runtime.
fn run(command: impl Future<Output = Result<()>>) -> Result<()> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|e| format!("couldn't start the async runtime: {e}"))?;
    let result = runtime.block_on(command);
    // Don't wait for a name lookup that is still going on.
    runtime.shutdown_background();
    result
}

/// Prints to standard output. A reader that has seen enough and closed the
/// pipe (`amd info … | head`) is no error.
fn print(text: &str) -> Result<()> {
    match std::io::stdout().lock().write_all(text.as_bytes()) {
        Err(e) if e.kind() != std::io::ErrorKind::BrokenPipe => Err(e.into()),
        _ => Ok(()),
    }
}

/// The link the user typed, if it is one this tool can open.
fn parse_url(s: &str) -> Result<Url> {
    let url = Url::parse(s.trim()).map_err(|e| format!("`{s}` isn't a valid URL: {e}"))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(format!(
            "only http and https links are supported, got `{}`",
            url.scheme()
        )
        .into());
    }
    Ok(url)
}
