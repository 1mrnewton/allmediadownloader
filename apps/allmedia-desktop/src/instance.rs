//! One running copy of the app, and links handed to it by other processes: a
//! second start, or the browser's helper.
//!
//! [`take_place`] comes before the log, the core and the window. Either it
//! makes this process the app, or it hands the links of the command line to
//! the app that runs. The app then answers others until its [`Reception`] is
//! closed, which is the first step of quitting.
//!
//! Links hold logins and headers hold cookies. The log gets the number of
//! links and their hosts, and an answer is one of a few fixed sentences.

use std::{
    ffi::OsString,
    path::{self, Path},
    sync::{Mutex, PoisonError},
    time::Duration,
};

use allmedia_core::{AddRequest, CoreError, CoreHandle};
use allmedia_ipc::{
    Answer, Claim, Client, Endpoint, Error, Event, Link, Listener, Reason, Reply, Request, claim,
};
use tokio::{
    runtime::{Builder, Runtime},
    select,
    sync::{mpsc, oneshot},
    task::JoinHandle,
};
use tracing::{info, warn};

use crate::{
    quit::wait_for,
    startup::{Cause, Failure},
};

/// How long a second start waits for the running app's answer. That one may
/// be starting itself, and wait for a third that is still saving.
const ANSWER_WAIT: Duration = Duration::from_secs(10);
/// How often a second start tries again when the running app ends before it
/// has taken anything.
const TRIES: usize = 3;
/// How long quitting waits for the answers under way.
const CLOSE_WAIT: Duration = Duration::from_secs(2);
/// The log names at most this many hosts of a hand-over.
const MOST_HOSTS: usize = 5;

/// What this process is to the app of its data folder.
#[derive(Debug)]
pub(crate) enum Place {
    /// It is the app. With an error, other processes can't reach it.
    App(Result<Claimed, Error>),
    /// Another process is, and it has taken over what there was to do.
    HandedOver,
    /// Another process is, and this one could give it nothing.
    Failed(Failure),
}

/// The links of a command line, as another process can use them too.
pub(crate) fn links(args: impl IntoIterator<Item = OsString>) -> Vec<Link> {
    args.into_iter()
        .map(|arg| arg.to_string_lossy().into_owned())
        .filter(|arg| !arg.trim().is_empty())
        .map(|arg| Link::new(from_anywhere(arg)))
        .collect()
}

/// The path of a torrent file with its folder in front: the running app has
/// another working folder than the terminal it was typed in.
fn from_anywhere(arg: String) -> String {
    let magnet = arg.get(..7);
    let is_link =
        arg.contains("://") || magnet.is_some_and(|start| start.eq_ignore_ascii_case("magnet:"));
    let extension = Path::new(&arg).extension();
    if is_link || !extension.is_some_and(|e| e.eq_ignore_ascii_case("torrent")) {
        return arg;
    }
    match path::absolute(&arg) {
        Ok(path) => path.to_string_lossy().into_owned(),
        Err(_) => arg,
    }
}

/// Makes this process the app of the data folder, or gives `links` to the one
/// that is. Without links that one shows its window.
pub(crate) fn take_place(data: &Path, links: &[Link]) -> Place {
    let runtime = Builder::new_multi_thread()
        .worker_threads(1)
        .thread_name("allmedia-instance")
        .enable_all()
        .build();
    let runtime = match runtime {
        Ok(runtime) => runtime,
        Err(source) => {
            let doing = "start the thread that serves other processes";
            return Place::App(Err(Error::Io { doing, source }));
        }
    };
    match runtime.block_on(decide(data, links)) {
        Decision::App(listener) => Place::App(Ok(Claimed { runtime, listener })),
        Decision::Alone(error) => Place::App(Err(error)),
        Decision::HandedOver => Place::HandedOver,
        Decision::Failed(why) => Place::Failed(failure(why, links.len(), data)),
    }
}

enum Decision {
    App(Listener),
    /// There is no meeting point, on a disk without locks or sockets for
    /// example. That is no reason not to start: the core lets only one
    /// process at the download list.
    Alone(Error),
    HandedOver,
    Failed(NotTaken),
}

/// Why the running app has not taken a request.
#[derive(Debug)]
enum NotTaken {
    /// It was about to end, and let the request go.
    Ended,
    /// It said no, with this sentence.
    Declined(String),
    Error(Error),
}

async fn decide(data: &Path, links: &[Link]) -> Decision {
    let endpoint = match Endpoint::new(data) {
        Ok(endpoint) => endpoint,
        Err(e) => return Decision::Alone(e),
    };
    for _ in 0..TRIES {
        let app = match claim(&endpoint).await {
            Ok(Claim::Primary(listener)) => return Decision::App(listener),
            Ok(Claim::Secondary(app)) => app,
            Err(e @ (Error::Unresponsive | Error::Version { .. })) => {
                return Decision::Failed(NotTaken::Error(e));
            }
            Err(e) => return Decision::Alone(e),
        };
        match hand_over(&app, links).await {
            Ok(()) => return Decision::HandedOver,
            // Its place is free, or about to be.
            Err(NotTaken::Ended) => {}
            Err(why) => return Decision::Failed(why),
        }
    }
    Decision::Failed(NotTaken::Ended)
}

/// Gives the running app the links, and has it show its window.
///
/// An `Add` leaves the window where it is, because it can as well come from
/// the browser. Here the user has started the app, so the window is asked for
/// in a request of its own.
async fn hand_over(app: &Client, links: &[Link]) -> Result<(), NotTaken> {
    if links.is_empty() {
        return ask(app, &Request::Show).await;
    }
    let links = links.to_vec();
    ask(app, &Request::Add { links }).await?;
    // The links are there, which is what counts.
    let _ = ask(app, &Request::Show).await;
    Ok(())
}

async fn ask(app: &Client, request: &Request) -> Result<(), NotTaken> {
    match app.send(request, ANSWER_WAIT).await {
        Ok(Reply::Accepted) => Ok(()),
        Ok(Reply::Refused(refusal)) if refusal.reason == Reason::Unanswered => Err(NotTaken::Ended),
        Ok(Reply::Refused(refusal)) => Err(NotTaken::Declined(refusal.message)),
        Err(Error::NotRunning) => Err(NotTaken::Ended),
        Err(e) => Err(NotTaken::Error(e)),
    }
}

/// What the user hears of it.
fn failure(why: NotTaken, links: usize, data: &Path) -> Failure {
    let cant_start = |cause, error: String| Failure::new(cause, data.to_owned(), error);
    match why {
        NotTaken::Declined(message) if links > 0 => Failure::not_added(links, message, None),
        NotTaken::Declined(message) => cant_start(Cause::NoAnswer, message),
        NotTaken::Ended => cant_start(
            Cause::NoAnswer,
            "the running app ended before it answered, several times".to_owned(),
        ),
        NotTaken::Error(Error::NoReply) if links > 0 => Failure::not_answered(links),
        NotTaken::Error(Error::Request(problem)) => Failure::not_added(
            links,
            "They can’t be handed to the running app.",
            Some(problem.to_string()),
        ),
        NotTaken::Error(e @ Error::Version { .. }) => {
            cant_start(Cause::OtherVersion, e.to_string())
        }
        NotTaken::Error(e) => cant_start(Cause::NoAnswer, e.to_string()),
    }
}

/// This process is the app. What others ask of it waits until it is served.
#[derive(Debug)]
pub(crate) struct Claimed {
    runtime: Runtime,
    listener: Listener,
}

impl Claimed {
    /// Serves other processes from now on, beginning with those that asked
    /// while the app was starting. The receiver gets an [`Answer`] for each
    /// one that wants to see the window. Dropping it refuses the request.
    pub(crate) fn serve(self, core: CoreHandle) -> (Reception, mpsc::UnboundedReceiver<Answer>) {
        let (show, shows) = mpsc::unbounded_channel();
        let (stop, stopped) = oneshot::channel();
        let task = self
            .runtime
            .spawn(receive(self.listener, core, show, stopped));
        let reception = Reception {
            open: Mutex::new(Some((stop, task))),
            _runtime: self.runtime,
        };
        (reception, shows)
    }

    /// Leaves the place, because the app can't start. Whoever has asked
    /// meanwhile is refused and may try for itself.
    pub(crate) fn give_up(self) {
        self.runtime.block_on(self.listener.close());
    }
}

/// Where other processes reach the app, until it is closed.
#[derive(Debug)]
pub(crate) struct Reception {
    open: Mutex<Option<(oneshot::Sender<()>, JoinHandle<()>)>>,
    _runtime: Runtime,
}

impl Reception {
    /// Refuses what has no answer yet and makes room for the next start.
    /// Waits for the request under way, blocking the thread, but not for
    /// long. The core must still run.
    pub(crate) fn close(&self) {
        let open = self
            .open
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        let Some((stop, task)) = open else {
            return;
        };
        drop(stop);
        if wait_for(task, CLOSE_WAIT).is_none() {
            warn!(waited = ?CLOSE_WAIT, "a request of another process was not finished");
        }
    }
}

async fn receive(
    mut listener: Listener,
    core: CoreHandle,
    show: mpsc::UnboundedSender<Answer>,
    mut stopped: oneshot::Receiver<()>,
) {
    loop {
        let event = select! {
            biased;
            _ = &mut stopped => break,
            event = listener.next() => event,
        };
        match event {
            Some(Event::Request { request, answer }) => match request {
                Request::Add { links } => add_for_another(&core, links, answer).await,
                // Answered by the window's thread, so that a window that
                // hangs is not taken for one that came forward.
                Request::Show => {
                    let _ = show.send(answer);
                }
                Request::Ping => {
                    answer.accept();
                }
            },
            // Somebody left without a request. The listener has logged it.
            Some(_) => {}
            None => break,
        }
    }
    listener.close().await;
}

async fn add_for_another(core: &CoreHandle, links: Vec<Link>, answer: Answer) {
    info!(
        links = links.len(),
        hosts = hosts(&links),
        "links from another process"
    );
    let waited = match add(core, links).await {
        Ok(()) => answer.accept(),
        Err(why) => answer.refuse(why),
    };
    if !waited {
        warn!("the other process left before it had its answer");
    }
}

/// Adds the links that the core takes. If it takes none of them, says why, in
/// a sentence for the user that repeats nothing of the links.
pub(crate) async fn add(core: &CoreHandle, links: Vec<Link>) -> Result<(), &'static str> {
    let of = links.len();
    let mut errors = Vec::new();
    for link in links {
        if let Err(e) = core.add(request_for(link)).await {
            errors.push(e);
        }
    }
    let is_about_the_link = |e: &CoreError| matches!(e, CoreError::InvalidUrl(_));
    // A list that can't be saved matters more than a link that is none.
    let worst = errors.iter().find(|e| !is_about_the_link(e));
    let Some(worst) = worst.or(errors.first()) else {
        return Ok(());
    };
    let kind = if is_about_the_link(worst) {
        // The core's text can repeat how the link starts, and that may be the
        // start of a password.
        "invalid link".to_owned()
    } else {
        worst.to_string()
    };
    warn!(links = errors.len(), of, "links not added: {kind}");
    if errors.len() < of {
        return Ok(());
    }
    Err(sentence(worst))
}

/// The title and the page of a link have no place in the core.
fn request_for(link: Link) -> AddRequest {
    let headers = link.headers.into_iter();
    AddRequest {
        headers: headers.map(|h| (h.name, h.value)).collect(),
        // It can be `../../evil`. The core makes every name safe.
        filename: link.file_name,
        ..AddRequest::new(link.url)
    }
}

/// Why the core has not taken a link, for the user of the other process.
fn sentence(error: &CoreError) -> &'static str {
    match error {
        CoreError::InvalidUrl(_) => "The app can’t download links of this kind.",
        CoreError::Store(_) => "The app can’t save its download list. Its log has the details.",
        CoreError::Shutdown => "The app is closing.",
        _ => "The app can’t add downloads at the moment. Its log has the details.",
    }
}

/// Where the links lead, as the log may hold it.
fn hosts(links: &[Link]) -> String {
    let mut hosts: Vec<String> = Vec::new();
    for host in links.iter().map(Link::shown) {
        if !hosts.contains(&host) {
            hosts.push(host);
        }
    }
    let more = hosts.len().saturating_sub(MOST_HOSTS);
    hosts.truncate(MOST_HOSTS);
    let hosts = hosts.join(", ");
    match more {
        0 => hosts,
        more => format!("{hosts} and {more} more"),
    }
}
