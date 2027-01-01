//! `amd`, the All Media Downloader command-line tool.
//!
//! Both commands run a core of their own (`allmedia-core`), the same one as
//! in the desktop app, so a link is treated the same way everywhere.

// `eprintln` and `println` panic when the reader has gone: `ui::message` and
// `print` don't.
#![deny(clippy::print_stderr, clippy::print_stdout)]

mod args;
mod dest;
mod disk;
mod failure;
mod ffmpeg;
mod formats;
mod get;
mod info;
mod items;
mod kind;
mod link;
mod log;
mod paths;
mod record;
mod session;
mod several;
mod stop;
mod torrent;
mod ui;
mod wait;

use std::{io::Write, process::ExitCode};

use args::Command;
use stop::Stop;

type Result<T> = std::result::Result<T, Stop>;

fn main() -> ExitCode {
    let typed = args::readable(std::env::args_os().skip(1));
    // More than `amd get <link>`.
    let has_options = typed.as_ref().is_ok_and(|args| args.len() > 2);
    let command = match typed.and_then(args::parse) {
        Ok(c) => c,
        Err(e) => {
            ui::message(format_args!("error: {e}\n\nRun `amd --help` for usage."));
            return ExitCode::from(Stop::usage(e).code());
        }
    };
    let result = match command {
        Command::Help => print(&format!(
            "{}\n\nLog file: {}\n",
            args::USAGE,
            log::file().display()
        )),
        Command::Version => print(&format!("amd {}\n", env!("CARGO_PKG_VERSION"))),
        Command::Info(i) => {
            let source = link::source(&i.url, "info", has_options);
            log::start("info", source.as_ref().ok(), i.verbose);
            source.and_then(|source| run(async { print(&info::info(source, i).await?) }))
        }
        Command::Get(g) => {
            let source = link::source(&g.url, "get", has_options);
            log::start("get", source.as_ref().ok(), g.verbose);
            source.and_then(|source| run(get::get(source, g)))
        }
    };
    let Err(stop) = result else {
        return ExitCode::SUCCESS;
    };
    if let Some(words) = stop.words() {
        let why = ui::printable(&log::bare_links(&words.why));
        log::failed(&why);
        ui::message(format_args!("error: {why}"));
        if let Some(next) = &words.next {
            ui::message(ui::printable(&log::bare_links(next)));
        }
    }
    ExitCode::from(stop.code())
}

/// Runs one command on a tokio runtime.
fn run(command: impl Future<Output = Result<()>>) -> Result<()> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|e| Stop::failed(format!("couldn't start the async runtime: {e}")))?;
    let result = runtime.block_on(command);
    // Don't wait for a name lookup that is still going on.
    runtime.shutdown_background();
    result
}

/// Prints to standard output. A reader that has seen enough and closed the
/// pipe (`amd info … | head`) is no error.
fn print(text: &str) -> Result<()> {
    match std::io::stdout().lock().write_all(text.as_bytes()) {
        Err(e) if e.kind() != std::io::ErrorKind::BrokenPipe => {
            Err(Stop::failed(format!("couldn't print the answer: {e}")))
        }
        _ => Ok(()),
    }
}
