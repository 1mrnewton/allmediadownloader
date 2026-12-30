//! The side that is asked: the app.

use std::{
    collections::VecDeque, fmt, fs, future::pending, path::PathBuf, sync::Arc, time::Duration,
};

use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite},
    select,
    sync::{mpsc, oneshot},
    task::{JoinHandle, JoinSet},
    time::{Instant, sleep, sleep_until, timeout},
};

use crate::{
    ClientError, Endpoint, Error, Extension, LeftOut, Reason, Refusal, Reply, Request, VERSION,
    extension,
    frame::{self, DecodeError, FrameError},
    link::Secrets,
    lock::Lock,
    message::{self, Hello},
    note::{Note, Token},
    sys,
};

/// The most clients served at once. More wait in the system's queue until one
/// of these is done, or is sent away because it says nothing.
pub const MAX_CLIENTS: usize = 64;

/// For the greeting and the request together. They come from this machine, so
/// a client that means it needs a few milliseconds.
const READ_LIMIT: Duration = Duration::from_secs(3);
/// The same when all places are taken, so that silent clients can't hold up
/// the others for long. With places left there is no hurry: the machine may
/// be busy.
const PATIENCE: Duration = Duration::from_millis(250);
/// For a client to take in what is written to it.
const WRITE_LIMIT: Duration = Duration::from_secs(3);
/// For the app to answer a request.
const ANSWER_LIMIT: Duration = Duration::from_secs(30);
/// For a client to close its end once it has its reply.
const LEAVE_LIMIT: Duration = Duration::from_secs(1);
/// For the replies that are on their way when the app closes the listener.
const CLOSE_LIMIT: Duration = Duration::from_secs(1);
/// After the system refused to accept a client, as it does when the process
/// has too many files open.
const ACCEPT_PAUSE: Duration = Duration::from_millis(100);

/// What the app hears from its listener.
#[derive(Debug)]
#[non_exhaustive]
pub enum Event {
    /// A request that keeps to the limits. Never a [`Request::Ping`]. Links
    /// that break a limit are not in it any more: see [`Answer::left_out`].
    /// A [`Request::Cookies`] is one of the browser extension's.
    Request { request: Request, answer: Answer },
    /// The browser extension that sent a request, just before that request if
    /// it is one for the app. After a [`Request::Ping`] this is all the app
    /// hears. Left out when the app does not keep up.
    Heard(Extension),
    /// A client was dropped before it had a request. Nothing needs doing;
    /// [`ClientError::Version`] may be worth telling the user. Left out when
    /// the app does not keep up.
    Dropped(ClientError),
}

/// The way to answer one request. A request whose answer is dropped is
/// refused as [`Reason::Unanswered`].
#[must_use = "dropping it refuses the request"]
pub struct Answer {
    reply: oneshot::Sender<Reply>,
    /// What the message of a refusal must not repeat.
    secrets: Secrets,
    left_out: Vec<LeftOut>,
}

impl Answer {
    /// The links that broke a limit and were taken out of the request. The
    /// client hears of them when the request is accepted.
    pub fn left_out(&self) -> &[LeftOut] {
        &self.left_out
    }

    /// Tells the client that the app has taken the request, without the links
    /// that were left out. `false` if it no longer waits.
    pub fn accept(self) -> bool {
        self.accept_without([])
    }

    /// As [`Answer::accept`], for a request of which the app has not taken
    /// every link: `refused` has the index of each of the others among the
    /// links that the app got, and why, in a sentence of the app's own. An
    /// app that has taken none refuses the request instead.
    pub fn accept_without(self, refused: impl IntoIterator<Item = (usize, &'static str)>) -> bool {
        // Those that never reached the app moved the others up.
        let number = |index: usize| {
            let gone = self.left_out.iter();
            gone.fold(index + 1, |at, link| at + usize::from(link.number <= at))
        };
        let refused = refused.into_iter().map(|(index, why)| LeftOut {
            number: number(index),
            message: why.to_owned(),
        });
        let mut all: Vec<_> = refused.collect();
        all.extend(self.left_out);
        all.sort_by_key(|link| link.number);
        let reply = match all.is_empty() {
            true => Reply::Accepted,
            false => Reply::AcceptedWithout(all),
        };
        self.reply.send(reply).is_ok()
    }

    /// Tells the client that the app does not take the request, and why. The
    /// message is for people. The links of the request are shortened to their
    /// host in it, and its header values left out, as they are or as `{:?}`
    /// writes them. Only whole ones are recognised: never put a part of one
    /// in the message, such as a single cookie. It is cut off at any other
    /// link, so say first what matters.
    pub fn refuse(self, message: &str) -> bool {
        let refusal = Refusal::about(&self.secrets, Reason::Declined, message);
        self.reply.send(Reply::Refused(refusal)).is_ok()
    }

    /// As [`Answer::refuse`], with a sentence of the app's own. It has nothing
    /// of the request in it, so it arrives whole, also where it says how a
    /// link begins.
    pub fn refuse_with(self, sentence: &'static str) -> bool {
        let refusal = Refusal {
            reason: Reason::Declined,
            message: sentence.to_owned(),
        };
        self.reply.send(Reply::Refused(refusal)).is_ok()
    }
}

impl fmt::Debug for Answer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Answer").finish_non_exhaustive()
    }
}

/// Makes this process the app for as long as it lives. Dropping it frees the
/// place at once; [`Listener::close`] also finishes the replies under way.
#[derive(Debug)]
pub struct Listener {
    events: mpsc::Receiver<Event>,
    /// Ends the task when it is dropped, too.
    stop: Option<oneshot::Sender<()>>,
    task: JoinHandle<()>,
    address: sys::Address,
    note: PathBuf,
    /// Let go last, when the socket is gone.
    _lock: Lock,
}

impl Listener {
    pub(crate) async fn start(endpoint: &Endpoint, lock: Lock) -> Result<Self, Error> {
        let address = endpoint.address().clone();
        let note = Note::new(&address)?;
        note.write(&endpoint.note_path())?;
        let acceptor = sys::Acceptor::new(&address).await?;
        let (sender, events) = mpsc::channel(MAX_CLIENTS);
        let (stop, stopped) = oneshot::channel();
        Ok(Self {
            events,
            stop: Some(stop),
            task: tokio::spawn(run(acceptor, note.token.into(), sender, stopped)),
            address,
            note: endpoint.note_path(),
            _lock: lock,
        })
    }

    /// The next event. `None` only if the runtime it was made in is gone.
    pub async fn next(&mut self) -> Option<Event> {
        self.events.recv().await
    }

    /// Stops listening, refuses the requests that nobody has answered, waits
    /// a moment for the replies under way, and makes room for another
    /// process.
    pub async fn close(mut self) {
        // First, so that whoever starts now waits for the lock.
        self.withdraw();
        self.stop.take();
        self.events.close();
        while self.events.try_recv().is_ok() {}
        let _ = (&mut self.task).await;
    }

    fn withdraw(&self) {
        let _ = fs::remove_file(&self.note);
        self.address.remove();
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        self.task.abort();
        self.withdraw();
    }
}

async fn run(
    mut acceptor: sys::Acceptor,
    token: Arc<Token>,
    events: mpsc::Sender<Event>,
    mut stopped: oneshot::Receiver<()>,
) {
    let mut clients = JoinSet::new();
    // Those whose request has not come yet, the oldest first.
    let mut silent: VecDeque<Silent> = VecDeque::new();
    // When one was sent away and no place has become free since.
    let mut sent_one: Option<Instant> = None;
    loop {
        silent.retain(|client| !client.send_away.is_closed());
        let full = clients.len() >= MAX_CLIENTS;
        // One place is enough, so the next one may keep its own for now. But
        // the one that was sent away may stay: its request came just then.
        let oldest = silent.front().filter(|_| full);
        let since = oldest.map(|client| sent_one.map_or(client.since, |at| at.max(client.since)));
        select! {
            _ = &mut stopped => break,
            Some(_) = clients.join_next() => sent_one = None,
            () = out_of_patience(since) => {
                let client = silent.pop_front();
                if client.is_some_and(|client| client.send_away.send(()).is_ok()) {
                    sent_one = Some(Instant::now());
                }
            }
            accepted = acceptor.accept(), if !full => match accepted {
                Ok(stream) => {
                    let (send_away, sent_away) = oneshot::channel();
                    let since = Instant::now();
                    silent.push_back(Silent { since, send_away });
                    let (guard, token) = (acceptor.guard(), token.clone());
                    clients.spawn(serve(stream, guard, token, sent_away, events.clone()));
                }
                Err(error) => {
                    tracing::warn!(%error, "couldn't accept a client");
                    sleep(ACCEPT_PAUSE).await;
                }
            },
        }
    }
    drop(acceptor);
    let rest = async { while clients.join_next().await.is_some() {} };
    let _ = timeout(CLOSE_LIMIT, rest).await;
}

struct Silent {
    since: Instant,
    /// Closed as soon as the client has sent its request or is gone.
    send_away: oneshot::Sender<()>,
}

/// Never, if nobody is waited for.
async fn out_of_patience(since: Option<Instant>) {
    match since {
        Some(since) => sleep_until(since + PATIENCE).await,
        None => pending().await,
    }
}

async fn serve(
    mut stream: sys::ServerStream,
    guard: sys::Guard,
    token: Arc<Token>,
    sent_away: oneshot::Receiver<()>,
    events: mpsc::Sender<Event>,
) {
    let served = match guard.check(&stream) {
        Ok(true) => talk(&mut stream, &token, sent_away, &events).await,
        Ok(false) => Ok(()),
        Err(e) => Err(e),
    };
    if let Err(error) = served {
        tracing::warn!(%error, "dropped a client");
        let _ = events.try_send(Event::Dropped(error));
    }
}

/// One client: its greeting, ours, its request, our reply.
async fn talk<S>(
    stream: &mut S,
    token: &Token,
    sent_away: oneshot::Receiver<()>,
    events: &mpsc::Sender<Event>,
) -> Result<(), ClientError>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let received = async {
        select! {
            biased;
            received = timeout(READ_LIMIT, receive(stream, token)) => received.ok(),
            Ok(()) = sent_away => None,
        }
    };
    let (from, request) = match received.await {
        Some(Ok(Some(received))) => received,
        // It only wanted to know whether somebody is here.
        Some(Ok(None)) => return Ok(()),
        Some(Err(error)) => {
            if let ClientError::Version { .. } = error {
                leave(stream).await;
            }
            return Err(error);
        }
        None => return Err(ClientError::TooSlow),
    };
    if let Some(from) = from {
        // The client does not wait for the app to take note of it.
        let _ = events.try_send(Event::Heard(from));
    }
    let reply = match request {
        Ok((Request::Ping, _)) => Some(Reply::Accepted),
        Ok((request, left_out)) => ask(request, left_out, events).await,
        Err(refusal) => {
            tracing::warn!(reason = %refusal.message, "refused a request");
            Some(Reply::Refused(refusal))
        }
    };
    // Without a reply the client learns by the closed connection that it is
    // not known what became of its request.
    if let Some(reply) = reply {
        // Its texts are short.
        let reply = frame::encode(&reply).map_err(|_| ClientError::Protocol)?;
        write(stream, &reply).await?;
        leave(stream).await;
    }
    Ok(())
}

/// Who sent the request, and the request or why it must be refused.
type Received = (Option<Extension>, Result<(Request, Vec<LeftOut>), Refusal>);

/// The client's request. `None` if it left without one.
async fn receive<S>(stream: &mut S, token: &Token) -> Result<Option<Received>, ClientError>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let Some(hello) = frame::read(stream).await? else {
        return Ok(None);
    };
    let hello: Hello = frame::decode(&hello).map_err(|_| ClientError::Protocol)?;
    if !hello.is_ours() {
        return Err(ClientError::Protocol);
    }
    let ours = frame::encode(&Hello::of_the_app(token)).map_err(|_| ClientError::Protocol)?;
    write(stream, &ours).await?;
    if hello.version != VERSION {
        return Err(ClientError::Version {
            ours: VERSION,
            theirs: hello.version,
        });
    }
    let Some(body) = frame::read(stream).await? else {
        return Ok(None);
    };
    let from = extension::sender(&body);
    let request = match frame::decode::<Request>(&body) {
        // Nobody else has a user who has just asked for it.
        Ok(Request::Cookies { .. }) if from.is_none() => Err(Refusal::new(
            Reason::Invalid,
            "cookies are taken from the browser extension only",
        )),
        Ok(request) => request.sorted().map_err(Refusal::invalid),
        Err(DecodeError::Unexpected) => Err(message::not_understood(&body)),
        Err(DecodeError::NotJson) => return Err(ClientError::Protocol),
    };
    Ok(Some((from, request)))
}

/// Hands `request` to the app. `None` if it does not answer in time.
async fn ask(
    request: Request,
    left_out: Vec<LeftOut>,
    events: &mpsc::Sender<Event>,
) -> Option<Reply> {
    log(&request);
    for LeftOut { number, message } in &left_out {
        tracing::warn!(number, reason = %message, "left out a link");
    }
    let unanswered = || {
        let refusal = Refusal::new(Reason::Unanswered, "the app did not answer the request");
        Reply::Refused(refusal)
    };
    let (reply, answered) = oneshot::channel();
    let answer = Answer {
        reply,
        secrets: Secrets::of(&request),
        left_out,
    };
    let event = Event::Request { request, answer };
    let asked = async {
        if events.send(event).await.is_err() {
            return unanswered();
        }
        answered.await.unwrap_or_else(|_| unanswered())
    };
    let reply = timeout(ANSWER_LIMIT, asked).await.ok();
    if reply.is_none() {
        tracing::warn!("the app took too long to answer a request");
    }
    reply
}

fn log(request: &Request) {
    let links = match request {
        Request::Add { links } => links.as_slice(),
        Request::Cookies { cookies, .. } => {
            tracing::info!(cookies = cookies.len(), "cookies of a site");
            return;
        }
        Request::Show | Request::Ping => &[],
    };
    tracing::info!(request = request.name(), links = links.len(), "a request");
    for link in links {
        tracing::debug!(link = link.shown(), headers = link.headers.len(), "a link");
    }
}

async fn write(stream: &mut (impl AsyncWrite + Unpin), frame: &[u8]) -> Result<(), ClientError> {
    match timeout(WRITE_LIMIT, frame::write(stream, frame)).await {
        Ok(done) => done.map_err(|e| ClientError::Io(e.kind())),
        Err(_) => Err(ClientError::TooSlow),
    }
}

/// Waits for the client to close first. A Windows pipe that is closed on this
/// side may take with it what the client has not read yet.
async fn leave(stream: &mut (impl AsyncRead + Unpin)) {
    let _ = timeout(LEAVE_LIMIT, stream.read(&mut [0])).await;
}

impl From<FrameError> for ClientError {
    fn from(error: FrameError) -> Self {
        match error {
            FrameError::CutOff => Self::CutOff,
            FrameError::TooLong(bytes) => Self::TooLong(bytes),
            FrameError::Io(e) => Self::Io(e.kind()),
        }
    }
}
