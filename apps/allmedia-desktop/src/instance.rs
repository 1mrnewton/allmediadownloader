//! One running copy of the app, and what is handed to it by other processes:
//! links by a second start or the browser's helper, and by the helper alone
//! the cookies of a site.
//!
//! [`take_place`] comes before the log, the core and the window. Either it
//! makes this process the app, or it hands the links of the command line to
//! the app that runs. The app then answers others until its [`Reception`] is
//! closed, which is the first step of quitting.
//!
//! Links hold logins and headers hold cookies. The log gets the number of
//! links and their hosts, or of cookies, and an answer is one of a few sentences that repeat
//! nothing of them.

use std::{
    borrow::Cow,
    ffi::OsString,
    path::{Path, PathBuf},
    sync::{Mutex, PoisonError},
    time::Duration,
};

use allmedia_core::{AddRequest, Ask, CaughtPage, CoreError, CoreHandle, TorrentFile};
use allmedia_ipc::{
    Answer, Claim, Client, Endpoint, Error, Event, LeftOut, Link, LinkKind, Listener, Reason,
    Reply, Request, claim,
};
use tokio::{
    runtime::{Builder, Runtime},
    select,
    sync::{mpsc, oneshot},
    task::{JoinHandle, spawn_blocking},
};
use tracing::{info, warn};

use crate::{
    browsers::Browsers,
    open_links::{Wish, alone_if_own, from_anywhere, read},
    quit::wait_for,
    refused::{Refused, why},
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
/// A second start tells of at most this many links by their place.
const MOST_PLACES: usize = 3;

/// What this process is to the app of its data folder.
#[derive(Debug)]
pub(crate) enum Place {
    /// It is the app. With an error, other processes can't reach it.
    App(Result<Claimed, Error>),
    /// Another process is, and it has taken over what there was to do.
    HandedOver,
    /// Another process is, and the user has to hear of what became of the
    /// request.
    Failed(Failure),
}

/// The links of a command line, as another process can use them too.
pub(crate) fn links(args: impl IntoIterator<Item = OsString>) -> Vec<Link> {
    let args = args
        .into_iter()
        .map(|arg| arg.to_string_lossy().trim().to_owned())
        .filter(|arg| !arg.is_empty())
        .collect();
    alone_if_own(args)
        .into_iter()
        .map(|arg| Link::new(from_anywhere(arg)))
        .collect()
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
        Decision::App(listener) => Place::App(Ok(Claimed {
            runtime,
            listener,
            data: data.to_owned(),
        })),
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
    /// It said no, with this sentence, and has its window say so too.
    Declined(String),
    /// It made nothing of the request, and says so in this sentence.
    NotUnderstood(String),
    /// It has taken the links, but for these, and has not shown its window.
    /// They must not be sent again.
    NotShown(Vec<LeftOut>),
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
        return ask(app, &Request::Show).await.map(drop);
    }
    let links = links.to_vec();
    let added = match ask(app, &Request::Add { links }).await {
        // From here on the links are the running app's, whatever becomes of
        // its window: they are there also if it has ended since.
        Ok(left_out) => NotTaken::NotShown(left_out),
        Err(declined @ NotTaken::Declined(_)) => declined,
        Err(why) => return Err(why),
    };
    match ask(app, &Request::Show).await {
        // The window tells which links were refused, and why.
        Ok(_) => Ok(()),
        // Without it the answer is all there is.
        Err(_) => Err(added),
    }
}

/// The links that the running app has left out of the request it took.
async fn ask(app: &Client, request: &Request) -> Result<Vec<LeftOut>, NotTaken> {
    match app.send(request, ANSWER_WAIT).await {
        Ok(Reply::Accepted) => Ok(Vec::new()),
        Ok(Reply::AcceptedWithout(left_out)) => Ok(left_out),
        Ok(Reply::Refused(refusal)) => Err(match refusal.reason {
            Reason::Unanswered => NotTaken::Ended,
            Reason::Declined => NotTaken::Declined(refusal.message),
            _ => NotTaken::NotUnderstood(refusal.message),
        }),
        Err(Error::NotRunning) => Err(NotTaken::Ended),
        Err(e) => Err(NotTaken::Error(e)),
    }
}

/// What the user hears of it.
fn failure(why: NotTaken, links: usize, data: &Path) -> Failure {
    let cant_start = |cause, error: String| Failure::new(cause, data.to_owned(), error);
    match why {
        NotTaken::Declined(message) | NotTaken::NotUnderstood(message) => match links {
            0 => cant_start(Cause::NoAnswer, message),
            _ => Failure::not_added(links, message, None),
        },
        NotTaken::NotShown(left_out) => {
            Failure::not_shown(links, left_out.len(), places(&left_out))
        }
        NotTaken::Ended => cant_start(
            Cause::NoAnswer,
            "the running app ended before it answered, several times".to_owned(),
        ),
        NotTaken::Error(Error::NoReply) if links > 0 => Failure::not_answered(links),
        NotTaken::Error(Error::Request(problem)) => Failure::not_added(
            links,
            "This can’t be handed to the running app.",
            Some(problem.to_string()),
        ),
        NotTaken::Error(e @ Error::Version { .. }) => {
            cant_start(Cause::OtherVersion, e.to_string())
        }
        NotTaken::Error(e) => cant_start(Cause::NoAnswer, e.to_string()),
    }
}

/// Which links were left out, and why.
fn places(left_out: &[LeftOut]) -> Option<String> {
    let first = left_out.iter().take(MOST_PLACES);
    let mut places: Vec<_> = first
        .map(|link| {
            format!(
                "link {}: {}",
                link.number,
                link.message.trim_end_matches('.')
            )
        })
        .collect();
    if let more @ 1.. = left_out.len().saturating_sub(MOST_PLACES) {
        places.push(format!("and {more} more"));
    }
    (!places.is_empty()).then(|| places.join("; "))
}

/// What the window is to do about another process.
pub(crate) enum WindowTask {
    /// Come forward, and answer.
    Show(Answer),
    /// Tell the user of these links that were not added.
    Tell(Refused),
    /// Come forward and put one of these links into the link field.
    Offer(Vec<String>),
    /// Ask the user about the cookies of the page of `site`, and answer once
    /// that is asked. `json` has them as the core reads them.
    TakeCookies {
        site: String,
        json: Vec<u8>,
        answer: Answer,
    },
}

/// This process is the app. What others ask of it waits until it is served.
#[derive(Debug)]
pub(crate) struct Claimed {
    runtime: Runtime,
    listener: Listener,
    data: PathBuf,
}

impl Claimed {
    /// Serves other processes from now on, beginning with those that asked
    /// while the app was starting. The receiver gets what is for the window
    /// to do, in the order it was asked for. Dropping an [`Answer`] refuses
    /// the request.
    pub(crate) fn serve(
        self,
        core: CoreHandle,
    ) -> (Reception, mpsc::UnboundedReceiver<WindowTask>) {
        let (window, tasks) = mpsc::unbounded_channel();
        let (stop, stopped) = oneshot::channel();
        let browsers = Browsers::of(&self.data);
        let task = receive(self.listener, core, window, browsers.clone(), stopped);
        let task = self.runtime.spawn(task);
        let reception = Reception {
            open: Mutex::new(Some((stop, task))),
            browsers,
            _runtime: self.runtime,
        };
        (reception, tasks)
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
    browsers: Browsers,
    _runtime: Runtime,
}

impl Reception {
    /// The browsers whose extension has spoken to the app, now or in an
    /// earlier run. It keeps up with those that are heard from here on.
    pub(crate) fn browsers(&self) -> Browsers {
        self.browsers.clone()
    }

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
    window: mpsc::UnboundedSender<WindowTask>,
    browsers: Browsers,
    mut stopped: oneshot::Receiver<()>,
) {
    let mut saving = None;
    loop {
        let event = select! {
            biased;
            _ = &mut stopped => break,
            event = listener.next() => event,
        };
        match event {
            Some(Event::Request { request, answer }) => match request {
                Request::Add { links } => {
                    let left = open_for_another(&core, links, answer).await;
                    if !left.offered.is_empty() {
                        let _ = window.send(WindowTask::Offer(left.offered));
                    }
                    if let Some(refused) = left.refused {
                        let _ = window.send(WindowTask::Tell(refused));
                    }
                }
                // Answered by the window's thread, so that a window that
                // hangs is not taken for one that came forward.
                Request::Show => {
                    let _ = window.send(WindowTask::Show(answer));
                }
                Request::Ping => {
                    answer.accept();
                }
                Request::Cookies { site, cookies } => {
                    // The window's core reads them in the form the browser
                    // gives them. Writing it can't fail.
                    let json = serde_json::to_vec(&cookies).unwrap_or_default();
                    let _ = window.send(WindowTask::TakeCookies { site, json, answer });
                }
            },
            Some(Event::Heard(from)) => {
                browsers.heard(from);
                // The next request does not wait for the disk.
                let browsers = browsers.clone();
                saving = Some(spawn_blocking(move || browsers.save()));
            }
            // Somebody left without a request. The listener has logged it.
            Some(_) => {}
            None => break,
        }
    }
    listener.close().await;
    // The last one has all that was heard.
    if let Some(saving) = saving {
        let _ = saving.await;
    }
}

/// What the window has to do about links from outside, beside those that the
/// core has taken.
#[derive(Default)]
pub(crate) struct Left {
    /// For the link field.
    pub(crate) offered: Vec<String>,
    /// To tell the user of.
    pub(crate) refused: Option<Refused>,
}

/// Does what the links ask for, and answers. If they are all refused, the
/// answer says why, in the words that the user hears.
async fn open_for_another(core: &CoreHandle, links: Vec<Link>, answer: Answer) -> Left {
    // Those too broken for the core to see count as well.
    let left_out = answer.left_out().len();
    let of = links.len() + left_out;
    info!(
        links = links.len(),
        left_out,
        hosts = hosts(&links),
        "links from another process"
    );
    let (offered, refused) = open_each(core, links).await;
    let reasons = refused
        .iter()
        .map(|(index, text, e)| (*index, why(text, e)));
    let reasons: Vec<_> = reasons.collect();
    let refused = tell_of(refused, left_out, of);
    let waited = match &refused {
        Some(all) if all.is_all() => match all.reason() {
            Cow::Borrowed(sentence) => answer.refuse_with(sentence),
            Cow::Owned(said) => answer.refuse(&said),
        },
        _ => answer.accept_without(reasons),
    };
    if !waited {
        warn!("the other process left before it had its answer");
    }
    Left { offered, refused }
}

/// Does what these links ask for, which the system or the command line gave
/// to this process.
pub(crate) async fn open(core: &CoreHandle, links: Vec<Link>) -> Left {
    let of = links.len();
    info!(
        links = of,
        hosts = hosts(&links),
        "links opened with the app"
    );
    let (offered, refused) = open_each(core, links).await;
    let refused = tell_of(refused, 0, of);
    Left { offered, refused }
}

/// Adds what is to be added. Returned are the links that are for the link
/// field, and those that were refused.
async fn open_each(core: &CoreHandle, links: Vec<Link>) -> (Vec<String>, Vec<NotAdded>) {
    let (mut offered, mut refused) = (Vec::new(), Vec::new());
    let (mut places, mut to_add) = (Vec::new(), Vec::new());
    for (index, link) in links.into_iter().enumerate() {
        match read(&link.url) {
            Wish::Add(url) => {
                places.push(index);
                to_add.push(Link { url, ..link });
            }
            // From here on it is the user's, and nothing that came with it.
            Wish::Offer(url) => offered.push(url),
            Wish::Show => {}
            Wish::Nothing(text) => {
                refused.push((index, text, CoreError::InvalidUrl(String::new())));
            }
        }
    }
    let not_added = try_each(core, to_add).await.into_iter();
    refused.extend(not_added.map(|(at, text, e)| (places[at], text, e)));
    refused.sort_by_key(|(index, ..)| *index);
    (offered, refused)
}

/// Adds the links that the core takes, and tells of the others.
pub(crate) async fn add_each(core: &CoreHandle, links: Vec<Link>) -> Option<Refused> {
    let of = links.len();
    tell_of(try_each(core, links).await, 0, of)
}

/// Adds the torrents of these files, each as a download of its own, and tells
/// of what is none. The core reads each file once and up to 32 MiB, on a
/// thread for that: afterwards the user can do with them what they like.
pub(crate) async fn add_files(core: &CoreHandle, files: Vec<PathBuf>) -> Option<Refused> {
    let of = files.len();
    let (files, others): (Vec<_>, Vec<_>) = files.into_iter().partition(|f| is_torrent_file(f));
    let texts = files.iter().map(|_| String::new()).collect();
    let refused = try_all(
        core,
        texts,
        files.into_iter().map(request_for_file).collect(),
    )
    .await;
    let refused = refused.into_iter().map(|(_, text, e)| (text, e));
    let refused = Refused::of_files(refused.collect(), others.len(), of)?;
    warn!("{}", refused.log_line());
    Some(refused)
}

/// By its name. What is in it is for the core to say.
pub(crate) fn is_torrent_file(path: &Path) -> bool {
    let extension = path.extension();
    extension.is_some_and(|e| e.eq_ignore_ascii_case("torrent"))
}

fn request_for_file(file: PathBuf) -> AddRequest {
    AddRequest {
        // What is asked about media is asked about torrents.
        ask: Ask::AsSet,
        ..AddRequest::torrent(TorrentFile::Path(file))
    }
}

/// A link that the core did not take: its index, its text and why.
type NotAdded = (usize, String, CoreError);

async fn try_each(core: &CoreHandle, links: Vec<Link>) -> Vec<NotAdded> {
    let texts = links.iter().map(|link| link.url.clone()).collect();
    try_all(core, texts, links.into_iter().map(request_for).collect()).await
}

/// `texts` are what is told of each of the `requests` if it is refused.
async fn try_all(
    core: &CoreHandle,
    texts: Vec<String>,
    requests: Vec<AddRequest>,
) -> Vec<NotAdded> {
    // In one go: the window asks about them together.
    let jobs = match core.add_many(requests).await {
        Ok(batch) => batch.jobs,
        // The core has stopped, and takes none of them.
        Err(_) => texts.iter().map(|_| Err(CoreError::Shutdown)).collect(),
    };
    let links = texts.into_iter().zip(jobs).enumerate();
    links
        .filter_map(|(index, (text, job))| Some((index, text, job.err()?)))
        .collect()
}

/// For the window and the log: what of the `of` links was not added.
/// `left_out` of them never reached this process.
fn tell_of(refused: Vec<NotAdded>, left_out: usize, of: usize) -> Option<Refused> {
    let refused = refused.into_iter().map(|(_, text, e)| (text, e));
    let refused = Refused::new(refused.collect(), of);
    let refused = Refused::and_left_out(refused, left_out, of)?;
    warn!("{}", refused.log_line());
    Some(refused)
}

/// What the core is to do with a link of another process. Which of the link
/// and its page is downloaded is for the core to decide.
fn request_for(link: Link) -> AddRequest {
    // From outside, or typed. See `from_anywhere`.
    let file = Path::new(&link.url);
    if file.is_absolute() && is_torrent_file(file) {
        return request_for_file(file.to_owned());
    }
    let headers = link.headers.into_iter();
    let wants_link = match link.kind {
        // What the page's player loaded. The page itself may have it better.
        Some(LinkKind::Caught) => false,
        // The user has chosen this very file.
        Some(LinkKind::Chosen | LinkKind::Download) => true,
        // An extension that knows no kinds. What it caught, or had from the
        // menu, has the title of its tab. The browser's own download only has
        // the link of the page it was started on, and often no name yet.
        None => link.page_url.is_some() && link.page_title.is_none(),
    };
    // A page that has no address on the web can still have a title.
    let has_page = link.page_url.is_some() || link.page_title.is_some();
    let page = has_page.then(|| CaughtPage {
        url: link.page_url.unwrap_or_default(),
        title: link.page_title,
        wants_link,
    });
    AddRequest {
        headers: headers.map(|h| (h.name, h.value)).collect(),
        // It can be `../../evil`. The core makes every name safe.
        filename: link.file_name,
        page,
        // One that leads to media waits for the user to pick the quality,
        // unless the settings say that nobody is asked.
        ask: Ask::AsSet,
        ..AddRequest::new(link.url)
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

#[cfg(test)]
mod tests {
    use std::{env, fs, thread, time::SystemTime};

    use allmedia_core::{
        AskQuality, Change, Core, CoreConfig, Format, FormatKind, Headers, JobState, JobView,
        MediaInfo, Protocol, Registry, Url,
    };
    use allmedia_extract::{BoxFuture, ExtractCx, ExtractError, Extraction, Extractor, Generic};
    use allmedia_ipc::{Browser, Extension, Header, Refusal};
    use allmedia_testkit::{Server, ServerConfig, serve};

    use super::*;
    use crate::{
        quit::{LastSave, QUIT_WAIT},
        start_core,
        testing::{Folders, PATIENCE, only_job, wait_until},
    };

    /// The running app, with a window that comes forward when it is asked to.
    struct App {
        core: CoreHandle,
        browsers: Browsers,
        last_save: LastSave,
    }

    /// The window's side, looked at by the test.
    type Tasks = mpsc::UnboundedReceiver<WindowTask>;

    impl App {
        fn start(folders: &Folders) -> Self {
            let (app, mut tasks) = Self::serve(claimed(folders), folders);
            thread::spawn(move || {
                while let Some(task) = tasks.blocking_recv() {
                    if let WindowTask::Show(answer) = task {
                        answer.accept();
                    }
                }
            });
            app
        }

        fn serve(claimed: Claimed, folders: &Folders) -> (Self, Tasks) {
            let core = start_core(&folders.0.paths()).unwrap();
            let (reception, tasks) = claimed.serve(core.clone());
            let app = Self {
                browsers: reception.browsers(),
                last_save: LastSave::new(core.clone(), QUIT_WAIT).closing(Some(reception)),
                core,
            };
            (app, tasks)
        }

        fn jobs(&self) -> Vec<JobView> {
            wait_for(self.core.list(), PATIENCE).unwrap().unwrap()
        }
    }

    /// They go to the window as the core reads them, and to nobody else. Only
    /// what the extension's helper says is heard at all.
    #[test]
    fn cookies_are_for_the_window_to_ask_about() {
        let folders = Folders::new("cookies");
        let (_app, mut tasks) = App::serve(claimed(&folders), &folders);
        let given = r#"[{"name":"sid","value":"s3cr3t","domain":".a.example","hostOnly":false,
            "path":"/","secure":true,"httpOnly":true,"session":false,
            "expirationDate":4102444800.5}]"#;
        let given: serde_json::Value = serde_json::from_str(given).unwrap();
        let cookies = Request::Cookies {
            site: "www.a.example".into(),
            cookies: serde_json::from_value(given.clone()).unwrap(),
        };
        // A second start of the app, and whoever else has the client.
        let reply = request(&folders, &cookies).unwrap();
        assert!(matches!(&reply, Reply::Refused(r) if r.reason == Reason::Invalid));

        let edge = Extension::new(Browser::Edge, "1").unwrap();
        let why = "Finish the import that is open in the app first.";
        let reply = thread::scope(|scope| {
            let asked = scope.spawn(|| request_from(Some(&edge), &folders, &cookies));
            match tasks.blocking_recv() {
                Some(WindowTask::TakeCookies { site, json, answer }) => {
                    assert_eq!(site, "www.a.example");
                    let json: serde_json::Value = serde_json::from_slice(&json).unwrap();
                    assert_eq!(json, given);
                    answer.refuse_with(why);
                }
                _ => panic!("no cookies came"),
            }
            asked.join().unwrap()
        });
        assert!(matches!(reply, Ok(Reply::Refused(r)) if r.message == why));
    }

    /// Brings the window forward, which must be the next thing it is to do.
    fn come_forward(tasks: &mut Tasks) {
        match tasks.blocking_recv() {
            Some(WindowTask::Show(answer)) => assert!(answer.accept()),
            Some(WindowTask::Tell(_)) => panic!("links were refused"),
            Some(WindowTask::Offer(_)) => panic!("links were offered"),
            Some(WindowTask::TakeCookies { .. }) => panic!("cookies came"),
            None => panic!("nobody has asked"),
        }
    }

    fn claimed(folders: &Folders) -> Claimed {
        match take_place(&folders.0.data, &[]) {
            Place::App(Ok(claimed)) => claimed,
            other => panic!("not the app: {other:?}"),
        }
    }

    /// Another program's request, such as the browser's helper makes.
    fn request(folders: &Folders, request: &Request) -> Result<Reply, Error> {
        request_from(None, folders, request)
    }

    /// The same, with what the browser's extension says of itself.
    fn request_from(
        from: Option<&Extension>,
        folders: &Folders,
        request: &Request,
    ) -> Result<Reply, Error> {
        let client = Client::new(&Endpoint::new(&folders.0.data).unwrap());
        Runtime::new()
            .unwrap()
            .block_on(client.send_from(from, request, PATIENCE))
    }

    fn send(folders: &Folders, links: Vec<Link>) -> Result<Reply, Error> {
        request(folders, &Request::Add { links })
    }

    fn file_server() -> (Runtime, Server) {
        let runtime = Runtime::new().unwrap();
        let server = runtime.block_on(serve(ServerConfig::new(64 * 1024)));
        (runtime, server)
    }

    fn args(args: &[&str]) -> Vec<Link> {
        links(args.iter().map(OsString::from))
    }

    fn urls(links: Vec<Link>) -> Vec<String> {
        links.into_iter().map(|link| link.url).collect()
    }

    #[test]
    fn a_torrent_file_is_found_from_every_folder() {
        let here = |name| env::current_dir().unwrap().join(name).display().to_string();
        assert_eq!(
            urls(args(&["a.torrent", "in/a: b.TORRENT"])),
            [here("a.torrent"), here("in/a: b.TORRENT")]
        );
        let absolute = here("a.torrent");
        assert_eq!(urls(args(&[&absolute])), [absolute]);
    }

    #[test]
    fn everything_else_is_handed_over_as_it_was_typed() {
        let typed = [
            "https://a.example/b.torrent",
            "magnet:?xt=urn:btih:a&dn=b.torrent",
            "MAGNET:?dn=b.torrent",
            "file:///a/b.torrent",
            "a.zip",
            "é",
        ];
        assert_eq!(urls(args(&typed)), typed);
        let around = typed.map(|text| format!(" {text}\r\n"));
        assert_eq!(urls(args(&around.each_ref().map(String::as_str))), typed);
        // A second start with nothing but these is one without links.
        assert_eq!(args(&["", " "]), []);
    }

    #[test]
    fn an_own_link_is_handed_over_alone() {
        let own = "allmedia:add";
        let other = "https://a.example/f.exe";
        assert_eq!(urls(args(&[own, other])), [own]);
        assert_eq!(urls(args(&[" ", other, " ALLMEDIA: "])), ["ALLMEDIA:"]);
    }

    #[test]
    fn a_link_comes_with_its_headers_and_a_harmless_name() {
        let folders = Folders::new("handed");
        let app = App::start(&folders);
        let (_runtime, server) = file_server();
        let link = Link {
            page_url: Some("https://page.example/".to_owned()),
            page_title: Some("A page".to_owned()),
            headers: vec![
                Header::new("Cookie", "session=s3cr3t"),
                Header::new("Referer", "https://page.example/"),
            ],
            file_name: Some("../../evil".to_owned()),
            ..Link::new(server.url())
        };
        assert_eq!(send(&folders, vec![link]).unwrap(), Reply::Accepted);

        wait_until("the download to end", || {
            let job = only_job(&app.core);
            assert!(!matches!(job.state, JobState::Failed { .. }), "{job:?}");
            job.state == JobState::Completed
        });
        let file = only_job(&app.core).dest.unwrap();
        assert_eq!(file.parent().unwrap(), folders.0.downloads);
        assert_eq!(file.file_name().unwrap(), "_.._evil");
        assert_eq!(fs::read(file).unwrap(), *server.body);
        // The core looks at the link before it downloads it, and may look
        // without the headers.
        let log = server.state.request_log.lock().unwrap();
        let download = log.iter().rfind(|r| r.header("range").is_some()).unwrap();
        assert_eq!(download.header("cookie"), Some("session=s3cr3t"));
        assert_eq!(download.header("referer"), Some("https://page.example/"));
    }

    #[test]
    fn an_answer_repeats_nothing_of_the_links() {
        let folders = Folders::new("bad");
        let app = App::start(&folders);
        let bad = |url: &str| Link {
            headers: vec![Header::new("Cookie", "session=s3cr3t; lang=en")],
            page_title: Some("hunter5".to_owned()),
            ..Link::new(url)
        };
        let all_bad = vec![
            bad("ftp://bob:hunter2@files.example/v?token=tok3n"),
            bad("hunter3:rest"),
        ];
        let Reply::Refused(Refusal { reason, message }) = send(&folders, all_bad).unwrap() else {
            panic!("taken");
        };
        assert_eq!(reason, Reason::Declined);
        assert_eq!(
            message,
            "1 of them is an FTP link, which can’t be downloaded yet."
        );
        assert_eq!(app.jobs(), []);

        // One of two is enough. The good one is there.
        let (_runtime, server) = file_server();
        let mixed = vec![bad("hunter3:rest"), Link::new(server.url())];
        assert_eq!(
            send(&folders, mixed).unwrap(),
            without(&[(
                1,
                "This isn’t a link. Links start with http://, https:// or magnet:"
            )])
        );
        assert_eq!(only_job(&app.core).url, server.url().as_str());
    }

    /// The answer to a hand-over of which these links were not added.
    fn without(links: &[(usize, &str)]) -> Reply {
        let left_out = links.iter().map(|&(number, message)| LeftOut {
            number,
            message: message.to_owned(),
        });
        Reply::AcceptedWithout(left_out.collect())
    }

    #[test]
    fn a_link_with_a_line_break_costs_the_other_two_nothing() {
        let folders = Folders::new("line-break");
        let (app, mut tasks) = App::serve(claimed(&folders), &folders);
        let (_runtime, server) = file_server();
        let good = |n| format!("{}?{n}", server.url());
        let broken = format!("{}?hunter2\nhunter3", server.url());
        let links = |urls: &[&str]| urls.iter().copied().map(Link::new).collect::<Vec<_>>();

        let three = links(&[&good(1), &good(2), &broken]);
        let answer = send(&folders, three).unwrap();
        assert_eq!(answer, without(&[(3, "a link is not valid")]));
        let mut added: Vec<_> = app.jobs().into_iter().map(|job| job.url).collect();
        added.sort();
        assert_eq!(added, [good(1), good(2)]);
        let said = |tasks: &mut Tasks| match tasks.try_recv() {
            Ok(WindowTask::Tell(refused)) => refused.toast(),
            _ => panic!("the window is not told"),
        };
        assert_eq!(
            said(&mut tasks),
            "1 of 3 links wasn’t added. This link has a mistake in it. Copy it again."
        );

        // One that the core refuses is named by its place among all of them.
        let mixed = links(&[&broken, "magnet:?hunter2", &good(3)]);
        assert_eq!(
            send(&folders, mixed).unwrap(),
            without(&[
                (1, "a link is not valid"),
                (2, "This link has a mistake in it. Copy it again."),
            ])
        );
        assert_eq!(
            said(&mut tasks),
            "2 of 3 links weren’t added. This link has a mistake in it. Copy it again."
        );
        assert_eq!(app.jobs().len(), 3);

        // Without a good one the whole is refused.
        let sent = send(&folders, links(&[&broken, &broken]));
        assert!(matches!(sent, Err(Error::Request(_))), "{sent:?}");
        let Reply::Refused(refusal) = send(&folders, links(&[&broken, "magnet:?hunter2"])).unwrap()
        else {
            panic!("taken");
        };
        let why = "This link has a mistake in it. Copy it again.";
        assert_eq!(refusal.message, why);
        assert_eq!(said(&mut tasks), format!("2 links weren’t added. {why}"));
        assert_eq!(app.jobs().len(), 3);
    }

    /// The links are there, so the user is told that, and they are not sent a
    /// second time.
    #[test]
    fn a_window_that_stays_away_is_told_and_the_links_are_there_once() {
        let folders = Folders::new("unseen");
        let (app, mut tasks) = App::serve(claimed(&folders), &folders);
        let (_runtime, server) = file_server();
        let good = |n| format!("{}?{n}", server.url());
        let mut start = |urls: &[&str]| {
            let links = args(urls);
            let mut asked = 0;
            let place = thread::scope(|scope| {
                let second = scope.spawn(|| take_place(&folders.0.data, &links));
                while !second.is_finished() {
                    match tasks.try_recv() {
                        // As if the window were gone.
                        Ok(WindowTask::Show(answer)) => {
                            asked += 1;
                            drop(answer);
                        }
                        Ok(_) => {}
                        Err(_) => thread::sleep(Duration::from_millis(5)),
                    }
                }
                second.join().unwrap()
            });
            assert_eq!(asked, 1);
            match place {
                Place::Failed(failure) => failure.to_string(),
                other => panic!("{other:?}"),
            }
        };
        assert_eq!(
            start(&[&good(1)]),
            "The link was added. The running app didn’t show its window. \
             Start it again to see it in the list."
        );
        assert_eq!(app.jobs().len(), 1);
        let broken = format!("{}?hunter2\nhunter3", server.url());
        assert_eq!(
            start(&[&good(2), "magnet:?hunter2", &good(3), &broken]),
            "2 of 4 links were added. The running app didn’t show its window. \
             Start it again to see them in the list. (link 2: This link has a \
             mistake in it. Copy it again; link 4: a link is not valid)"
        );
        assert_eq!(app.jobs().len(), 3);
    }

    #[test]
    fn a_link_goes_to_the_core_with_its_page() {
        let caught = |title: Option<&str>, name: Option<&str>| {
            let link = Link {
                page_url: Some("https://page.example/watch".to_owned()),
                page_title: title.map(str::to_owned),
                file_name: name.map(str::to_owned),
                ..Link::new("https://cdn.example/v.mp4")
            };
            let request = request_for(link);
            assert_eq!(request.filename.as_deref(), name);
            request.page.unwrap()
        };
        let page = |title: Option<&str>, wants_link| CaughtPage {
            url: "https://page.example/watch".to_owned(),
            title: title.map(str::to_owned),
            wants_link,
        };
        assert_eq!(caught(Some("A"), None), page(Some("A"), false));
        assert_eq!(caught(Some("A"), Some("v.mp4")), page(Some("A"), false));
        // What the browser was about to download itself. It can have no name
        // for the file yet.
        assert_eq!(caught(None, Some("v.mp4")), page(None, true));
        assert_eq!(caught(None, None), page(None, true));
        let bare = || Link::new("https://a.example/");
        assert!(request_for(bare()).page.is_none());
        // The extension leaves out an address that is not of the web.
        let titled = request_for(Link {
            page_title: Some("A".to_owned()),
            ..bare()
        });
        let page = titled.page.unwrap();
        assert_eq!((&*page.url, page.title.as_deref()), ("", Some("A")));
    }

    #[test]
    fn a_link_that_says_its_kind_is_not_judged_by_its_title() {
        for (kind, wants_link) in [
            (LinkKind::Caught, false),
            (LinkKind::Chosen, true),
            (LinkKind::Download, true),
        ] {
            for title in [None, Some("A".to_owned())] {
                let request = request_for(Link {
                    kind: Some(kind),
                    page_url: Some("https://page.example/watch".to_owned()),
                    page_title: title.clone(),
                    ..Link::new("https://cdn.example/v.mp4")
                });
                let page = request.page.unwrap();
                assert_eq!((page.wants_link, page.title), (wants_link, title));
            }
            // Nobody has told of a page.
            let request = request_for(Link {
                kind: Some(kind),
                ..Link::new("https://cdn.example/v.mp4")
            });
            assert_eq!(request.page, None);
        }
    }

    /// As the extension says it when the browser starts.
    #[test]
    fn a_browser_that_was_heard_is_known_also_after_a_restart() {
        let folders = Folders::new("browsers-heard");
        let app = App::start(&folders);
        assert_eq!(app.browsers.known(), []);
        let before = SystemTime::now() - Duration::from_secs(1);
        let chrome = Extension::new(Browser::Chrome, "0.1.0").unwrap();
        let firefox = Extension::new(Browser::Firefox, "0.2.0").unwrap();
        for from in [&firefox, &chrome] {
            let reply = request_from(Some(from), &folders, &Request::Ping);
            assert_eq!(reply.unwrap(), Reply::Accepted);
        }
        // A program that is no browser is none.
        let reply = request(&folders, &Request::Ping);
        assert_eq!(reply.unwrap(), Reply::Accepted);
        // The ping has its answer before the app has heard of it.
        wait_until("both to be known", || app.browsers.known().len() == 2);
        let known = app.browsers.known();
        assert_eq!([&known[0].from, &known[1].from], [&chrome, &firefox]);
        for one in &known {
            assert!(before <= one.at && one.at <= SystemTime::now(), "{one:?}");
        }
        assert!(app.last_save.run());
        drop(app);

        let file = folders.0.data.join("browsers");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&file).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        assert_eq!(fs::read_to_string(&file).unwrap().lines().count(), 2);
        let app = App::start(&folders);
        assert_eq!(app.browsers.known(), known);

        // Whatever it asks for, a browser is heard.
        let newer = Extension::new(Browser::Chrome, "0.3.0").unwrap();
        let reply = request_from(Some(&newer), &folders, &Request::Show);
        assert_eq!(reply.unwrap(), Reply::Accepted);
        assert_eq!(app.browsers.known()[0].from, newer);
        assert!(app.last_save.run());
    }

    /// The messages that the native host's tests send through the host. The
    /// extension's own code writes them.
    const FROM_EXTENSION: &str =
        include_str!("../../allmedia-native-host/tests/from-extension.json");

    /// The links of each of them, which this server has.
    fn from_extension(server: &Server) -> Vec<Vec<Link>> {
        let here = FROM_EXTENSION
            .replace("https://cdn.test", &server.base)
            .replace("https://files.test", &server.base);
        let messages: Vec<serde_json::Value> = serde_json::from_str(&here).unwrap();
        let links = messages.into_iter().map(|mut m| m["links"].take());
        links.map(|m| serde_json::from_value(m).unwrap()).collect()
    }

    #[test]
    fn what_the_extension_sends_is_in_the_core_with_everything() {
        let folders = Folders::new("from-extension");
        let app = App::start(&folders);
        let (_runtime, server) = file_server();
        let stream = "#EXTM3U\n#EXT-X-TARGETDURATION:1\n#EXTINF:1,\n1.ts\n#EXT-X-ENDLIST\n";
        let bodies = [
            ("/v/master.m3u8?sig=s3cr3t", stream.as_bytes().to_vec()),
            ("/v/The%20clip.mp4?sig=s3cr3t", vec![2; 2000]),
            ("/Report.pdf?sig=s3cr3t", vec![3; 3000]),
            ("/In%20full.mp4?sig=s3cr3t", vec![4; 4000]),
            ("/get/7?sig=s3cr3t", vec![5; 5000]),
            ("/get/8?sig=s3cr3t", vec![6; 6000]),
            ("/w/untitled.m3u8?sig=s3cr3t", stream.as_bytes().to_vec()),
        ];
        for (path, body) in &bodies {
            server.add_body(path, body.clone(), path);
        }
        let messages = from_extension(&server);
        let secret = "session=s3cr3t";
        let (site, watch) = ("https://site.test/", "https://site.test/watch?v=7");
        let expected = [
            ("A talk_ part 1_2", Some(secret), Some(site)),
            ("The clip.mp4", Some(secret), Some(site)),
            ("Report.pdf", None, None),
            ("In full.mp4", None, None),
            ("Slides (1).zip", None, Some(watch)),
            ("8", None, Some(watch)),
            ("untitled", Some(secret), Some(site)),
        ];
        assert_eq!(messages.len(), expected.len());
        for ((links, (path, body)), (name, cookie, referer)) in
            messages.into_iter().zip(&bodies).zip(expected)
        {
            let url = links[0].url.clone();
            assert_eq!(send(&folders, links).unwrap(), Reply::Accepted);
            let job = || app.jobs().into_iter().find(|job| job.url == url).unwrap();
            let is_file = !path.contains(".m3u8");
            wait_until("the server to be asked", || match is_file {
                true => job().state == JobState::Completed,
                false => !server.state.requests_to(path).is_empty(),
            });
            let job = job();
            assert!(job.name.starts_with(name), "{job:?}");
            assert_eq!(job.details.page_host.as_deref(), Some("site.test"));
            if is_file {
                let file = job.dest.unwrap();
                assert_eq!(file.file_name().unwrap(), name);
                assert_eq!(fs::read(file).unwrap(), *body);
            }
            for request in server.state.requests_to(path) {
                assert_eq!(request.header("cookie"), cookie, "{path}");
                assert_eq!(request.header("referer"), referer, "{path}");
            }
        }
    }

    /// The site of the page that all of the messages name. Every page of it
    /// has this one video.
    struct Site(Url);

    impl Extractor for Site {
        fn id(&self) -> &'static str {
            "testsite"
        }

        fn matches(&self, url: &Url) -> bool {
            url.host_str() == Some("site.test")
        }

        fn extract<'a>(
            &'a self,
            _: &'a ExtractCx,
            url: &'a Url,
        ) -> BoxFuture<'a, Result<Extraction, ExtractError>> {
            let format = Format {
                id: "720".into(),
                kind: FormatKind::Muxed,
                protocol: Protocol::Http,
                url: self.0.clone(),
                track: None,
                ext: "mp4".into(),
                vcodec: None,
                acodec: None,
                width: None,
                height: Some(720),
                fps: None,
                tbr_kbps: None,
                filesize: None,
                language: None,
                note: None,
                http_headers: Headers::default(),
            };
            let info = MediaInfo {
                extractor: "testsite".into(),
                id: "7".into(),
                title: "Sunset".into(),
                webpage_url: url.clone(),
                description: None,
                uploader: None,
                timestamp: None,
                duration_ms: None,
                thumbnails: vec![],
                formats: vec![format],
                subtitles: vec![],
                http_headers: Headers::default(),
                is_live: false,
                drm: false,
                left_out: vec![],
            };
            Box::pin(async { Ok(Extraction::Media(Box::new(info))) })
        }
    }

    /// Hands over what the extension wrote, without its kinds if it is an
    /// `older` one, to an app that has an extractor for the site of the page.
    /// The links for which it took the page's video, and those it went for.
    fn read_and_saved(older: bool) -> (Vec<String>, Vec<String>) {
        let folders = Folders::new(if older { "from-older" } else { "from-site" });
        let (runtime, server) = file_server();
        let own = "/own.mp4";
        let video = vec![200; 9000];
        server.add_body(own, video.clone(), own);
        let mut extractors = Registry::new();
        extractors.add(Site(server.url_for(own)));
        extractors.set_fallback(Generic);
        let config = CoreConfig {
            extractors,
            ..CoreConfig::new(&folders.0.downloads)
        };
        let core = Core::start(config).unwrap();
        let ask = Change::AskQuality(AskQuality::Never);
        runtime.block_on(core.change_setting(ask)).unwrap();
        let (reception, _tasks) = claimed(&folders).serve(core.clone());

        let (mut read, mut saved) = (Vec::new(), Vec::new());
        for (n, mut links) in from_extension(&server).into_iter().enumerate() {
            let link = links[0].url.clone();
            let path = link.strip_prefix(&server.base).unwrap().to_owned();
            let body = vec![n as u8; 1000];
            server.add_body(&path, body.clone(), &path);
            if older {
                links[0].kind = None;
            }
            assert_eq!(send(&folders, links).unwrap(), Reply::Accepted);
            let job = || {
                let jobs = wait_for(core.list(), PATIENCE).unwrap().unwrap();
                jobs.into_iter().find(|job| job.url == link).unwrap()
            };
            let failed = || matches!(job().state, JobState::Failed { .. });
            wait_until("the download to end", || {
                job().state == JobState::Completed || failed()
            });
            let path = path.replace("?sig=s3cr3t", "");
            // What this server has for a stream is none. That it was asked for
            // is all there is to know.
            if failed() {
                assert!(path.ends_with(".m3u8"), "{:?}", job());
                saved.push(path);
                continue;
            }
            let file = fs::read(job().dest.unwrap()).unwrap();
            if file == video {
                read.push(path);
            } else {
                assert!(file == body, "{path}");
                saved.push(path);
            }
        }
        reception.close();
        wait_for(core.shutdown(), PATIENCE).unwrap().unwrap();
        (read, saved)
    }

    #[test]
    fn a_page_of_a_site_replaces_what_was_caught_and_not_what_was_chosen() {
        let (read, saved) = read_and_saved(false);
        // The last one is of a page that has no title yet.
        assert_eq!(
            read,
            ["/v/master.m3u8", "/v/The%20clip.mp4", "/w/untitled.m3u8"]
        );
        let chosen = ["/Report.pdf", "/In%20full.mp4", "/get/7", "/get/8"];
        assert_eq!(saved, chosen);
    }

    /// It can only be told by the title, which is right for most of them.
    #[test]
    fn a_link_of_an_older_extension_is_judged_as_before() {
        let (read, saved) = read_and_saved(true);
        assert_eq!(
            read,
            ["/v/master.m3u8", "/v/The%20clip.mp4", "/In%20full.mp4"]
        );
        assert_eq!(
            saved,
            ["/Report.pdf", "/get/7", "/get/8", "/w/untitled.m3u8"]
        );
    }

    #[test]
    fn a_request_that_comes_during_the_start_is_served_after_it() {
        let folders = Folders::new("early");
        let claimed = claimed(&folders);
        let (_runtime, server) = file_server();
        thread::scope(|scope| {
            let second = scope.spawn(|| {
                let links = [Link::new(server.url())];
                take_place(&folders.0.data, &links)
            });
            // The core takes its time.
            thread::sleep(Duration::from_millis(300));
            assert!(!second.is_finished());

            let (app, mut tasks) = App::serve(claimed, &folders);
            // The user has started the app again and wants to see it.
            come_forward(&mut tasks);
            assert!(matches!(second.join().unwrap(), Place::HandedOver));
            assert_eq!(only_job(&app.core).url, server.url().as_str());
        });
    }

    #[test]
    fn links_from_outside_leave_the_window_where_it_is() {
        let folders = Folders::new("quiet");
        let (_app, mut tasks) = App::serve(claimed(&folders), &folders);
        let (_runtime, server) = file_server();
        let link = Link::new(server.url());
        assert_eq!(send(&folders, vec![link]).unwrap(), Reply::Accepted);
        assert!(tasks.try_recv().is_err());
    }

    /// One of the app's own never gets to the core, and each of the others is
    /// answered by its own place.
    #[test]
    fn a_link_for_the_link_field_goes_to_the_window_alone() {
        let folders = Folders::new("offered");
        let (app, mut tasks) = App::serve(claimed(&folders), &folders);
        let (_runtime, server) = file_server();
        let good = server.url().to_string();
        let own = "allmedia:add?url=https%3A%2F%2Fa.example%2Ff";
        assert_eq!(
            send(&folders, vec![Link::new(own)]).unwrap(),
            Reply::Accepted
        );
        assert!(app.jobs().is_empty());
        let mut offered = || match tasks.blocking_recv() {
            Some(WindowTask::Offer(links)) => links,
            _ => panic!("no link is offered"),
        };
        assert_eq!(offered(), ["https://a.example/f"]);

        let links = [
            "allmedia:add?url=ftp%3A%2F%2Fa.example",
            own,
            &good,
            "notalink",
        ];
        let no_link = "This isn’t a link. Links start with http://, https:// or magnet:";
        assert_eq!(
            send(&folders, links.map(Link::new).to_vec()).unwrap(),
            without(&[(1, "FTP links can’t be downloaded yet."), (4, no_link)])
        );
        assert_eq!(offered(), ["https://a.example/f"]);
        match tasks.blocking_recv() {
            Some(WindowTask::Tell(refused)) => {
                assert_eq!(refused.texts(), ["ftp://a.example", "notalink"]);
            }
            _ => panic!("the window is not told"),
        }
        assert_eq!(only_job(&app.core).url, good);
    }

    #[test]
    fn a_second_start_has_the_window_tell_of_the_links_that_were_refused() {
        let folders = Folders::new("mixed");
        let (app, mut tasks) = App::serve(claimed(&folders), &folders);
        let (_runtime, server) = file_server();
        let good = server.url().to_string();
        thread::scope(|scope| {
            let second = scope.spawn(|| {
                // Behind a magnet link the others would not be taken.
                let links = args(&[&good, "magnet:?xt=urn:btih:abc", "notalink"]);
                take_place(&folders.0.data, &links)
            });
            // Before it comes forward, so that this is what the user sees.
            match tasks.blocking_recv() {
                Some(WindowTask::Tell(refused)) => {
                    assert_eq!(refused.texts(), ["magnet:?xt=urn:btih:abc", "notalink"]);
                    assert_eq!(
                        refused.toast(),
                        "2 of 3 links weren’t added. 1 of them has a mistake in it."
                    );
                }
                _ => panic!("the window is not told"),
            }
            come_forward(&mut tasks);
            assert!(matches!(second.join().unwrap(), Place::HandedOver));
        });
        assert_eq!(only_job(&app.core).url, good);
    }

    #[test]
    fn the_window_tells_also_when_all_links_of_a_second_start_were_refused() {
        let folders = Folders::new("all-bad");
        let (app, mut tasks) = App::serve(claimed(&folders), &folders);
        let links = args(&["notalink", "magnet:?xt=urn:btih:abc"]);
        let said = "2 links weren’t added. 1 of them isn’t a link.";
        let start = || take_place(&folders.0.data, &links);
        let told = |tasks: &mut Tasks| match tasks.blocking_recv() {
            Some(WindowTask::Tell(refused)) => assert_eq!(refused.toast(), said),
            _ => panic!("the window is not told"),
        };
        thread::scope(|scope| {
            let second = scope.spawn(start);
            told(&mut tasks);
            come_forward(&mut tasks);
            // Once is enough.
            assert!(matches!(second.join().unwrap(), Place::HandedOver));
        });

        // A window that does not come forward has told nobody.
        thread::scope(|scope| {
            let second = scope.spawn(start);
            told(&mut tasks);
            match tasks.blocking_recv() {
                Some(WindowTask::Show(answer)) => drop(answer),
                _ => panic!("nobody has asked for the window"),
            }
            match second.join().unwrap() {
                Place::Failed(failure) => assert_eq!(failure.to_string(), said),
                other => panic!("{other:?}"),
            }
        });
        assert_eq!(app.jobs(), []);
    }

    #[test]
    fn a_link_that_comes_during_quitting_is_taken_or_refused_and_never_lost() {
        let folders = Folders::new("late");
        let app = App::start(&folders);
        let (_runtime, server) = file_server();
        let mut taken = 0;
        thread::scope(|scope| {
            let sender = scope.spawn(|| {
                for taken in 0.. {
                    match send(&folders, vec![Link::new(server.url())]) {
                        Ok(Reply::Accepted) => {}
                        // Both say that the app has not taken it.
                        Ok(Reply::Refused(refusal)) if refusal.reason == Reason::Unanswered => {
                            return taken;
                        }
                        Err(Error::NotRunning) => return taken,
                        other => panic!("{other:?}"),
                    }
                }
                unreachable!()
            });
            wait_until("some links", || app.jobs().len() > 5);
            assert!(app.last_save.run());
            taken = sender.join().unwrap();
        });
        drop(app);

        let app = App::start(&folders);
        assert_eq!(app.jobs().len(), taken);
        assert!(app.last_save.run());
    }

    #[test]
    fn a_start_during_quitting_waits_and_is_the_app() {
        let folders = Folders::new("next");
        let core = start_core(&folders.0.paths()).unwrap();
        let (reception, _tasks) = claimed(&folders).serve(core.clone());
        reception.close();
        // The place is free, and the download list is not yet.
        thread::scope(|scope| {
            let second = scope.spawn(|| App::serve(claimed(&folders), &folders).0);
            thread::sleep(Duration::from_millis(300));
            assert!(!second.is_finished());
            wait_for(core.shutdown(), PATIENCE).unwrap().unwrap();
            assert_eq!(second.join().unwrap().jobs(), []);
        });
    }

    #[test]
    fn a_start_that_failed_leaves_its_place_to_the_next() {
        let folders = Folders::new("gave-up");
        let first = claimed(&folders);
        thread::scope(|scope| {
            let second = scope.spawn(|| take_place(&folders.0.data, &[]));
            thread::sleep(Duration::from_millis(300));
            assert!(!second.is_finished());
            first.give_up();
            assert!(matches!(second.join().unwrap(), Place::App(Ok(_))));
        });
    }

    #[test]
    fn without_a_window_nobody_is_told_that_it_came_forward() {
        let folders = Folders::new("no-window");
        let (_app, tasks) = App::serve(claimed(&folders), &folders);
        drop(tasks);
        // To a second start this means that the app is ending.
        assert!(matches!(
            request(&folders, &Request::Show),
            Ok(Reply::Refused(refusal)) if refusal.reason == Reason::Unanswered
        ));
    }

    /// An app of another build, as far as this one gets with it.
    #[cfg(unix)]
    #[test]
    fn an_app_of_another_version_is_named_as_such() {
        use std::{
            io::{Read, Write},
            os::unix::{fs::DirBuilderExt, net::UnixListener},
        };

        let folders = Folders::new("v");
        let data = folders.0.data.canonicalize().unwrap();
        let ipc = data.join("ipc");
        fs::DirBuilder::new().mode(0o700).create(&ipc).unwrap();
        let lock = fs::File::create(ipc.join("lock")).unwrap();
        lock.lock().unwrap();
        // The path of a socket must be short, so it gets a folder of its own.
        let meeting = Path::new("/tmp").join(format!("amd-{}", std::process::id()));
        fs::DirBuilder::new().mode(0o700).create(&meeting).unwrap();
        let token = "0".repeat(32);
        let note = format!(r#"{{"token":"{token}","address":"{}"}}"#, meeting.display());
        fs::write(ipc.join("app"), note).unwrap();
        let socket = UnixListener::bind(meeting.join("socket")).unwrap();
        thread::spawn(move || {
            let (mut client, _) = socket.accept().unwrap();
            let hello = format!(r#"{{"protocol":"allmedia-ipc","version":2,"token":"{token}"}}"#);
            let length = u32::try_from(hello.len()).unwrap().to_le_bytes();
            client.write_all(&length).unwrap();
            client.write_all(hello.as_bytes()).unwrap();
            let _ = client.read_to_end(&mut Vec::new());
        });

        let place = take_place(&folders.0.data, &args(&["https://a.example/"]));
        let _ = fs::remove_dir_all(&meeting);
        let expected = Failure::new(
            Cause::OtherVersion,
            folders.0.data.clone(),
            "the running app is a newer build: it speaks version 2, this one version 1",
        );
        match place {
            Place::Failed(failure) => assert_eq!(failure, expected),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_second_start_says_what_became_of_its_links() {
        let data = Path::new("/data");
        let said = |why, links| failure(why, links, data).to_string();
        let error = NotTaken::Error;
        assert_eq!(
            said(NotTaken::Declined("The app is closing.".to_owned()), 2),
            "2 links weren’t added. The app is closing."
        );
        // An app of an older build may have other limits.
        assert_eq!(
            said(NotTaken::NotUnderstood("too many links".to_owned()), 1),
            "The link wasn’t added. too many links"
        );
        // Whether to add it again is for the user to find out.
        assert_eq!(
            said(error(Error::NoReply), 1),
            "The link may not have been added. The running app didn’t answer. \
             Look in its list before adding it again."
        );
        let too_many = Request::add(["a"; allmedia_ipc::MAX_LINKS + 1]).check();
        assert_eq!(
            said(error(Error::Request(too_many.unwrap_err())), 1001),
            "1,001 links weren’t added. This can’t be handed to the running app. \
             (more than 1000 links)"
        );
        let no_answer = "All Media Downloader can’t start. The app is already running, but it \
                         doesn’t answer. Quit it, then start it again.";
        for (why, links) in [
            (error(Error::Unresponsive), 1),
            (error(Error::NoReply), 0),
            (error(Error::OtherUser), 1),
            (NotTaken::Ended, 1),
            (NotTaken::Declined("No.".to_owned()), 0),
        ] {
            assert!(said(why, links).starts_with(no_answer));
        }
    }

    #[test]
    fn the_log_gets_a_few_hosts_and_no_more_of_a_link() {
        let mut links = args(&[
            "https://bob:hunter2@a.example/v?token=tok3n",
            "https://a.example/w",
            "/home/bob/a.torrent",
        ]);
        assert_eq!(hosts(&links), "https://a.example/…, …");
        links.extend((0..9).map(|n| Link::new(format!("https://{n}.example/v"))));
        assert_eq!(
            hosts(&links),
            "https://a.example/…, …, https://0.example/…, https://1.example/…, \
             https://2.example/… and 6 more"
        );
    }
}
