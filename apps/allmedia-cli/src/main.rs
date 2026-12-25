//! `amd`, the All Media Downloader command-line tool.
//!
//! Both commands run a core of their own (`allmedia-core`), the same one as
//! in the desktop app, so a link is treated the same way everywhere.

mod args;
mod dest;
mod get;
mod headers;
mod info;
mod log;
mod paths;
mod ui;

use std::{io::Write, process::ExitCode};

use allmedia_core::Url;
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
        Command::Help => print(&format!(
            "{}\n\nLog file: {}\n",
            args::USAGE,
            log::file().display()
        )),
        Command::Version => print(&format!("amd {}\n", env!("CARGO_PKG_VERSION"))),
        Command::Info { url, verbose } => {
            log::start("info", &url, verbose);
            run(async { print(&info::info(&url).await?) })
        }
        Command::Get(g) => {
            log::start("get", &g.url, g.verbose);
            run(get::get(g))
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            let why = log::bare_links(&e.to_string());
            log::failed(&why);
            eprintln!("error: {why}");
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

/// The link the user typed, if it is one this tool can open. What it says
/// about another names no login: it goes in the log.
fn parse_url(s: &str) -> Result<Url> {
    let url = Url::parse(s.trim())
        .map_err(|e| format!("`{}` isn't a valid URL: {e}", allmedia_log::bare_link(s)))?;
    if !matches!(url.scheme(), "http" | "https") {
        let mut why = "only http and https links are supported".to_owned();
        // In `name:password@host` the scheme is the name.
        if !s.contains('@') && !s.contains("%40") {
            why.push_str(&format!(", got `{}`", url.scheme()));
        }
        return Err(why.into());
    }
    Ok(url)
}
