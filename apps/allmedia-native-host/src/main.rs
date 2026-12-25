//! What the browser starts to reach All Media Downloader. It takes the
//! extension's messages on stdin, passes them on to the running app and
//! answers on stdout. See the README.

mod app;
mod frame;
mod message;
mod paths;
mod relay;

use std::{
    io::{self, ErrorKind},
    process::ExitCode,
};

use allmedia_ipc::MAX_FRAME;

use crate::{
    frame::Frame,
    message::{Answer, Code},
    relay::{Relay, report},
};

fn main() -> ExitCode {
    done(serve())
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
fn serve() -> io::Result<()> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let relay = Relay {
        data: paths::data(),
        app: app::find(),
    };
    let (mut input, mut output) = (io::stdin().lock(), io::stdout().lock());
    loop {
        match frame::read(&mut input, MAX_FRAME)? {
            Frame::Message(body) => {
                let answer = runtime.block_on(relay.answer(message::read(&body)));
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
