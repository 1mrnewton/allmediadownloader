//! Passing a request on to the app, which is started if it has to be.

use std::{
    io::{self, Write},
    path::PathBuf,
    time::{Duration, Instant},
};

use allmedia_ipc::{Client, Endpoint, Error, Extension, LeftOut, Reason, Reply, Request};
use tokio::time::sleep;

use crate::{
    app,
    message::{Answer, Code, Incoming},
};

/// For the app to take a request and say so.
const ANSWER_LIMIT: Duration = Duration::from_secs(15);
/// The same for a ping, which the app answers without its window.
const PING_LIMIT: Duration = Duration::from_secs(5);
/// For an app that was just started to listen.
const START_LIMIT: Duration = Duration::from_secs(15);
/// The pause before looking again whether it listens.
const RETRY: Duration = Duration::from_millis(50);

/// Where the app is.
#[derive(Debug)]
pub(crate) struct Relay {
    pub(crate) data: PathBuf,
    /// Its program, if it was found.
    pub(crate) app: Option<PathBuf>,
}

/// Why the app did not take a request.
#[derive(Debug)]
enum Failure {
    Ipc(Error),
    /// The app said no. The text is its own, for people.
    Refused(String),
    /// The app is of a build that does not know the request.
    TooOld,
    NoApp,
    Start(io::Error),
    /// It was started and does not listen yet.
    NotReady,
}

impl From<Error> for Failure {
    fn from(error: Error) -> Self {
        Self::Ipc(error)
    }
}

impl Relay {
    /// Does what the message asks. The one answer to it.
    pub(crate) async fn answer(&self, message: Incoming) -> Answer {
        let (id, from) = (message.id, message.from.as_ref());
        let request = match message.request {
            Ok(request) => request,
            Err(problem) => {
                report(&problem);
                return Answer::failed(id, Code::BadRequest, &problem);
            }
        };
        let done = match request {
            Request::Ping => self.ping(from).await.map(|up| Answer::running(id, up)),
            request @ Request::Cookies { .. } => {
                let done = self.hand_over(from, &request).await;
                done.map(|()| Answer::taken(id))
            }
            request => self.deliver(from, &request).await.map(|left_out| {
                if !left_out.is_empty() {
                    report(&format!("the app left out {} of the links", left_out.len()));
                }
                Answer::taken_without(id, left_out)
            }),
        };
        done.unwrap_or_else(|failure| {
            report(&failure.for_the_log());
            let (code, message) = failure.for_people();
            Answer::failed(id, code, &message)
        })
    }

    fn client(&self) -> Result<Client, Error> {
        Endpoint::new(&self.data).map(|endpoint| Client::new(&endpoint))
    }

    /// Whether the app runs. Never starts it.
    async fn ping(&self, from: Option<&Extension>) -> Result<bool, Failure> {
        let client = self.client()?;
        match client.send_from(from, &Request::Ping, PING_LIMIT).await {
            Ok(_) => Ok(true),
            Err(Error::NotRunning) => Ok(false),
            Err(e) => Err(e.into()),
        }
    }

    /// Gives cookies to the app if it runs. They are for the user who looks at
    /// it now, so they neither start it nor wait for it.
    async fn hand_over(&self, from: Option<&Extension>, request: &Request) -> Result<(), Failure> {
        let client = self.client()?;
        taken(client.send_from(from, request, ANSWER_LIMIT).await).map(drop)
    }

    /// The links that the app did not take, when it has taken the others.
    async fn deliver(
        &self,
        from: Option<&Extension>,
        request: &Request,
    ) -> Result<Vec<LeftOut>, Failure> {
        let client = self.client()?;
        match client.send_from(from, request, ANSWER_LIMIT).await {
            Err(Error::NotRunning) => {}
            other => return taken(other),
        }
        app::start(self.app.as_deref().ok_or(Failure::NoApp)?).map_err(Failure::Start)?;
        let deadline = Instant::now() + START_LIMIT;
        loop {
            // A ping can be sent as often as one likes. The request goes out
            // only once somebody listens, and again only if it was not sent.
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(Failure::NotReady);
            }
            match client.send(&Request::Ping, left).await {
                Ok(_) => match client.send_from(from, request, ANSWER_LIMIT).await {
                    Err(Error::NotRunning) => {}
                    other => return taken(other),
                },
                Err(Error::NotRunning | Error::Unresponsive | Error::NoReply) => {}
                Err(e) => return Err(e.into()),
            }
            sleep(RETRY).await;
        }
    }
}

fn taken(sent: Result<Reply, Error>) -> Result<Vec<LeftOut>, Failure> {
    match sent? {
        Reply::Accepted => Ok(Vec::new()),
        Reply::AcceptedWithout(left_out) => Ok(left_out),
        Reply::Refused(refusal) if refusal.reason == Reason::Unknown => Err(Failure::TooOld),
        Reply::Refused(refusal) => Err(Failure::Refused(refusal.message)),
    }
}

impl Failure {
    /// Without the app's own words about a request, which can have a part of
    /// a link in them.
    fn for_the_log(&self) -> String {
        match self {
            Self::Ipc(e) => e.to_string(),
            Self::Refused(_) => "the app refused the request".to_owned(),
            Self::TooOld => "the app does not know this kind of request".to_owned(),
            Self::NoApp => "the app is not beside this program".to_owned(),
            Self::Start(e) => format!("couldn't start the app: {e}"),
            Self::NotReady => "the app was started and does not listen".to_owned(),
        }
    }

    fn for_people(&self) -> (Code, String) {
        let (code, text) = match self {
            Self::Refused(message) if message.trim().is_empty() => (
                Code::Refused,
                "All Media Downloader did not take the request.",
            ),
            Self::Refused(message) => (Code::Refused, message.as_str()),
            Self::NoApp => (
                Code::NotRunning,
                "All Media Downloader is not running and was not found. Open it and try again.",
            ),
            Self::Start(_) => (
                Code::NotRunning,
                "All Media Downloader could not be started. Open it and try again.",
            ),
            Self::NotReady => (
                Code::NotRunning,
                "All Media Downloader was started but is not ready yet. Try again in a moment.",
            ),
            Self::Ipc(Error::NoReply) => (
                Code::UnknownOutcome,
                "All Media Downloader did not say whether it took the request. \
                 Look there before you try again.",
            ),
            Self::Ipc(Error::Version { ours, theirs }) if theirs > ours => (
                Code::Version,
                "The running All Media Downloader is newer than its connection to the browser. \
                 Install it again.",
            ),
            Self::Ipc(Error::Version { .. }) | Self::TooOld => (
                Code::Version,
                "The running All Media Downloader is an older version. Quit it and open it again.",
            ),
            Self::Ipc(Error::NotRunning) => (
                Code::NotRunning,
                "All Media Downloader is not running. Open it and try again.",
            ),
            Self::Ipc(Error::Unresponsive) => (
                Code::NotRunning,
                "All Media Downloader is running but does not respond. Quit it and open it again.",
            ),
            Self::Ipc(Error::Request(problem)) => {
                let text = format!("All Media Downloader can't take this: {problem}.");
                return (Code::BadRequest, text);
            }
            Self::Ipc(e) => {
                let text = format!("All Media Downloader can't be reached: {e}.");
                return (Code::NotRunning, text);
            }
        };
        (code, text.to_owned())
    }
}

/// One line for whoever looks at the browser's log. Never with anything of a
/// link in it.
pub(crate) fn report(line: &str) {
    // `eprintln` would panic if nobody reads any more.
    let _ = writeln!(io::stderr(), "allmedia-native-host: {line}");
}
