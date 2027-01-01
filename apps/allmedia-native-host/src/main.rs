//! What the browser starts to reach All Media Downloader. It takes the
//! extension's messages on stdin, passes them on to the running app and
//! answers on stdout. See the README.

mod app;
mod command;
mod frame;
mod manifest;
mod message;
mod paths;
mod relay;
#[cfg(any(windows, test))]
mod windows;

use std::{
    env,
    io::{self, ErrorKind, IsTerminal, Write},
    process::ExitCode,
};

use allmedia_ipc::MAX_FRAME;

use crate::{
    command::Command,
    frame::Frame,
    manifest::Starter,
    message::{Answer, Code},
    relay::{Limits, Relay, report},
};

fn main() -> ExitCode {
    let args: Vec<_> = env::args_os().skip(1).collect();
    if let Some(command) = args.first().and_then(Command::from_arg) {
        return match command::run(command, args.into_iter().skip(1)) {
            Ok(text) => done(io::stdout().write_all(text.as_bytes())),
            Err(problem) => {
                report(&problem.text);
                let Some(entry) = problem.taken_by else {
                    return ExitCode::FAILURE;
                };
                let _ = writeln!(io::stdout(), "{entry}");
                ExitCode::from(command::TAKEN)
            }
        };
    }
    if io::stdin().is_terminal() {
        // No browser, but a person who wonders what this is.
        let _ = io::stderr().write_all(command::USAGE.as_bytes());
        return ExitCode::from(2);
    }
    done(serve(Starter::from_args(&args)))
}

fn done(result: io::Result<()>) -> ExitCode {
    match result {
        Ok(()) => ExitCode::SUCCESS,
        // The browser has left.
        Err(e) if e.kind() == ErrorKind::BrokenPipe => ExitCode::SUCCESS,
        Err(e) => {
            report(&e.to_string());
            ExitCode::FAILURE
        }
    }
}

/// Answers one message after the other until the browser closes stdin. From
/// here on only [`frame::write`] may write to stdout.
fn serve(starter: Starter) -> io::Result<()> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let relay = Relay {
        data: paths::data(),
        app: app::find(),
        limits: Limits::find(),
    };
    let (mut input, mut output) = (io::stdin().lock(), io::stdout().lock());
    loop {
        match frame::read(&mut input, MAX_FRAME)? {
            Frame::Message(body) => {
                let answer = runtime.block_on(relay.answer(message::read(&body, starter)));
                frame::write(&mut output, &answer.json()?)?;
            }
            Frame::TooLong(length) => {
                report("a message is too long");
                let answer = Answer::failed(None, Code::BadRequest, "The message is too long.");
                frame::write(&mut output, &answer.json()?)?;
                frame::skip(&mut input, length)?;
            }
            Frame::CutOff => {
                report("the input ended inside a message");
                return Ok(());
            }
            Frame::End => return Ok(()),
        }
    }
}
