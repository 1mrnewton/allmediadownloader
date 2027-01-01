//! Which piece a worker brings next, and which server is left alone.
//!
//! A server can say with `Retry-After` how long it wants to be left alone. Up
//! to a length that is for [`Net`] to say ([`Net::sits_out`]) that is sat out
//! below. One that asks for more is [closed](Queue::close) until then: a worker
//! that gets pieces from it goes on for as long as it does, and no other one
//! asks it. When nobody gets anything any more, the fetch ends with the rest of
//! the wait.

use std::{
    collections::BTreeSet,
    sync::{Mutex, PoisonError},
    time::Duration,
};

use allmedia_net::{Net, NetError, RetryPolicy};
use tokio::{sync::watch, time::Instant};
use url::Url;

use crate::{Cancel, StreamError, error::server_only, pieces::Piece};

/// An end of time for a wait that no clock can hold.
const YEAR: Duration = Duration::from_secs(365 * 24 * 60 * 60);

/// A server, by what a browser would call one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Server {
    host: String,
    port: Option<u16>,
}

impl Server {
    pub(crate) fn of(url: &Url) -> Option<Self> {
        Some(Self {
            host: url.host_str()?.to_owned(),
            port: url.port_or_known_default(),
        })
    }
}

/// How long the server behind this failure wants to be left alone, if that is
/// too long to sit it out.
pub(crate) fn long_wait(net: &Net, error: &NetError) -> Option<Duration> {
    let is_for_now = RetryPolicy::is_retryable_status(error.status()?);
    error
        .retry_after()
        .filter(|wait| is_for_now && !net.sits_out(*wait))
        .map(|wait| wait.min(YEAR))
}

/// What a server turned away.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Refused {
    /// A piece. Whoever still gets others goes on with them.
    Piece,
    /// A key. No piece that has its key from there is begun any more.
    Key,
}

/// A server that is not asked any more, until the time it has named.
#[derive(Debug)]
pub(crate) struct Closed {
    server: Server,
    refused: Refused,
    until: Instant,
    /// What it said.
    answer: NetError,
}

impl Closed {
    /// `wait` is from [`long_wait`]. `None` if `asked` names no server.
    pub(crate) fn new(
        asked: &Url,
        refused: Refused,
        answer: &NetError,
        wait: Duration,
    ) -> Option<Self> {
        Some(Self {
            server: Server::of(asked)?,
            refused,
            until: Instant::now() + wait,
            answer: server_only(answer),
        })
    }

    /// Notes it among those that are known. Several requests are told the same:
    /// the longest wait counts.
    pub(crate) fn join(self, all: &mut Vec<Self>) {
        let is_same = |known: &Self| known.server == self.server && known.refused == self.refused;
        if all
            .iter()
            .any(|known| is_same(known) && known.until > self.until)
        {
            return;
        }
        all.retain(|known| !is_same(known));
        all.push(self);
    }

    pub(crate) fn is_over(&self) -> bool {
        self.until <= Instant::now()
    }

    pub(crate) fn is_of(&self, url: &Url) -> bool {
        Server::of(url).is_some_and(|server| server == self.server)
    }

    /// What is left of the wait, and what the server said.
    pub(crate) fn rest(&self) -> (Duration, NetError) {
        let wait = self.until.saturating_duration_since(Instant::now());
        (wait, server_only(&self.answer))
    }

    fn error(&self) -> StreamError {
        let (wait, answer) = self.rest();
        StreamError::RateLimited {
            wait: Some(wait),
            answer,
        }
    }
}

/// The server a worker got its last answer from. That one goes on giving it
/// pieces, as far as anybody knows.
#[derive(Debug, Default)]
pub(crate) struct Served(Mutex<Option<Server>>);

impl Served {
    pub(crate) fn set(&self, server: Option<Server>) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = server;
    }

    fn get(&self) -> Option<Server> {
        let server = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        server.clone()
    }
}

/// The pieces that are still to be brought, and who may be asked for them.
#[derive(Debug)]
pub(crate) struct Queue {
    /// Indexes of pieces, in playback order.
    todo: Vec<usize>,
    state: watch::Sender<State>,
}

#[derive(Debug)]
struct State {
    /// The next entry of `todo` that nobody has taken.
    next: usize,
    /// Pieces that were taken and given back.
    returned: BTreeSet<usize>,
    /// The workers that have a piece, or are about to take one.
    working: usize,
    closed: Vec<Closed>,
}

impl State {
    /// The first piece that nobody has.
    fn first(&self, todo: &[usize]) -> Option<usize> {
        let (next, returned) = (todo.get(self.next), self.returned.first());
        next.into_iter().chain(returned).min().copied()
    }

    fn remove(&mut self, index: usize) {
        if !self.returned.remove(&index) {
            self.next += 1;
        }
    }

    /// The server that keeps a worker from bringing `piece`: the place of it in
    /// `closed`.
    fn in_the_way(&self, piece: &Piece, served: Option<&Server>) -> Option<usize> {
        let server = Server::of(&piece.url);
        let keys = piece.key.as_ref().and_then(|key| Server::of(&key.uri));
        let is_served = served.is_some() && served == server.as_ref();
        self.closed.iter().position(|closed| {
            let here = Some(&closed.server);
            here == server.as_ref() && !is_served
                || closed.refused == Refused::Key && here == keys.as_ref()
        })
    }
}

/// What a worker finds when it looks for a piece.
enum Found {
    Piece(usize),
    /// Nothing for now: until somebody gives a piece back, or until then.
    Rest(Option<Instant>),
    /// All are brought.
    Nothing,
    End(StreamError),
}

impl Queue {
    /// A queue of the pieces in `todo` for so many workers.
    pub(crate) fn new(todo: Vec<usize>, workers: usize) -> Self {
        Self {
            todo,
            state: watch::Sender::new(State {
                next: 0,
                returned: BTreeSet::new(),
                working: workers,
                closed: Vec::new(),
            }),
        }
    }

    /// The pieces that somebody has taken at some time.
    pub(crate) fn taken(&self) -> &[usize] {
        &self.todo[..self.state.borrow().next]
    }

    /// The next piece for a worker that is done with its last one. `None` when
    /// there is none left and nobody can give one back, or when `halt` was
    /// used.
    ///
    /// # Errors
    ///
    /// When pieces are left, but nobody is at work any more, and the server of
    /// the next one wants to be left alone.
    pub(crate) async fn take(
        &self,
        pieces: &[Piece],
        served: &Served,
        halt: &Cancel,
    ) -> Result<Option<usize>, StreamError> {
        let served = served.get();
        let mut changes = self.state.subscribe();
        let mut rests = false;
        loop {
            // Whatever changes from here on is seen below.
            changes.borrow_and_update();
            if halt.is_cancelled() {
                return Ok(None);
            }
            let until = match self.look(pieces, served.as_ref(), rests) {
                Found::Piece(index) => return Ok(Some(index)),
                Found::Nothing => return Ok(None),
                Found::End(error) => return Err(error),
                Found::Rest(until) => until,
            };
            rests = true;
            let over = async {
                match until {
                    Some(until) => tokio::time::sleep_until(until).await,
                    None => std::future::pending().await,
                }
            };
            tokio::select! {
                biased;
                () = halt.cancelled() => return Ok(None),
                // An error can't come: this has the sender.
                _ = changes.changed() => {}
                () = over => {}
            }
        }
    }

    /// Takes a piece, or counts the worker as one that rests. In one step, so
    /// that the last one that is at work knows it.
    fn look(&self, pieces: &[Piece], served: Option<&Server>, rests: bool) -> Found {
        let mut found = Found::Nothing;
        self.state.send_if_modified(|state| {
            state.closed.retain(|closed| !closed.is_over());
            let first = state.first(&self.todo);
            let closed = first.and_then(|index| state.in_the_way(&pieces[index], served));
            if let (Some(index), None) = (first, closed) {
                state.remove(index);
                state.working += usize::from(rests);
                found = Found::Piece(index);
                return false;
            }
            state.working -= usize::from(!rests);
            let closed = closed.map(|place| &state.closed[place]);
            found = match (state.working, closed) {
                (0, Some(closed)) => Found::End(closed.error()),
                (0, None) => Found::Nothing,
                (_, closed) => Found::Rest(closed.map(|closed| closed.until)),
            };
            state.working == 0
        });
        found
    }

    /// Gives a piece back that `take` handed out.
    pub(crate) fn put_back(&self, index: usize) {
        self.state.send_modify(|state| {
            state.returned.insert(index);
        });
    }

    /// The server of `asked` wants to be left alone for `wait`, which was its
    /// `answer`. Returns the error that stands for it.
    pub(crate) fn close(
        &self,
        asked: &Url,
        refused: Refused,
        answer: &NetError,
        wait: Duration,
    ) -> StreamError {
        if let Some(closed) = Closed::new(asked, refused, answer, wait) {
            self.state.send_if_modified(|state| {
                closed.join(&mut state.closed);
                false
            });
        }
        StreamError::RateLimited {
            wait: Some(wait),
            answer: server_only(answer),
        }
    }

    /// Whether a worker may ask for `url`. Once it has asked, it is not served
    /// any more until an answer comes.
    ///
    /// # Errors
    ///
    /// When the server wants to be left alone, and is not at it to serve this
    /// worker.
    pub(crate) fn may_ask(&self, url: &Url, served: &Served) -> Result<(), StreamError> {
        let last = served.get();
        let is_served = last.is_some() && last == Server::of(url);
        served.set(None);
        if is_served {
            return Ok(());
        }
        let state = self.state.borrow();
        let mut closed = state.closed.iter();
        match closed.find(|closed| closed.is_of(url) && !closed.is_over()) {
            Some(closed) => Err(closed.error()),
            None => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use allmedia_net::StatusCode;

    use super::*;
    use crate::{PieceId, pieces::PieceKey};

    const HOUR: Duration = Duration::from_secs(3600);

    fn url(link: &str) -> Url {
        Url::parse(link).expect("a url")
    }

    fn pieces(links: &[(&str, Option<&str>)]) -> Vec<Piece> {
        let piece = |(index, (link, key)): (usize, &(&str, Option<&str>))| Piece {
            id: PieceId::Segment(index),
            url: url(link),
            range: None,
            name: index.to_string(),
            identity: 0,
            key: key.map(|key| PieceKey {
                uri: Arc::new(url(key)),
                iv: [0; 16],
                sequence: None,
            }),
            seconds: None,
            refuse_page: false,
        };
        links.iter().enumerate().map(piece).collect()
    }

    fn answer() -> NetError {
        NetError::Status {
            status: StatusCode::TOO_MANY_REQUESTS,
            url: Box::new(url("http://user:pass@a.example/1?sig=s3cr3t")),
            retry_after: Some(HOUR),
        }
    }

    /// The wait in the error of a fetch that ends here.
    fn wait(ended: Result<Option<usize>, StreamError>) -> Duration {
        match ended {
            Err(StreamError::RateLimited {
                wait: Some(wait),
                answer,
            }) => {
                let shown = answer.url().map(Url::as_str);
                assert_eq!(shown, Some("http://a.example/"));
                wait
            }
            other => panic!("expected a wait, got {other:?}"),
        }
    }

    #[tokio::test(start_paused = true)]
    async fn who_is_served_takes_over_and_the_others_come_back_when_the_time_is_over() {
        let pieces = pieces(&[("http://a.example/1", None); 4]);
        let queue = Arc::new(Queue::new(vec![0, 1, 2, 3], 2));
        let halt = Cancel::new();
        let (first, second) = (Served::default(), Arc::new(Served::default()));
        assert_eq!(queue.take(&pieces, &first, &halt).await.unwrap(), Some(0));
        assert_eq!(queue.take(&pieces, &second, &halt).await.unwrap(), Some(1));
        first.set(Server::of(&pieces[0].url));
        let _ = queue.close(&pieces[1].url, Refused::Piece, &answer(), HOUR);
        queue.put_back(1);

        // The one that was refused rests, and the other gets its piece.
        let rests = tokio::spawn({
            let (queue, second, pieces) = (Arc::clone(&queue), Arc::clone(&second), pieces.clone());
            async move { queue.take(&pieces, &second, &Cancel::new()).await }
        });
        tokio::time::sleep(HOUR / 2).await;
        assert_eq!(queue.take(&pieces, &first, &halt).await.unwrap(), Some(1));
        assert!(queue.may_ask(&pieces[1].url, &first).is_ok());
        assert!(!rests.is_finished());
        tokio::time::sleep(HOUR).await;
        assert_eq!(rests.await.unwrap().unwrap(), Some(2));
        assert!(queue.may_ask(&pieces[2].url, &second).is_ok());
    }

    #[tokio::test(start_paused = true)]
    async fn the_last_one_at_work_ends_the_fetch_with_the_rest_of_the_wait() {
        let pieces = pieces(&[("http://a.example/1", None), ("http://a.example/2", None)]);
        let queue = Queue::new(vec![0, 1], 1);
        let (halt, served) = (Cancel::new(), Served::default());
        assert_eq!(queue.take(&pieces, &served, &halt).await.unwrap(), Some(0));
        served.set(Server::of(&pieces[0].url));
        let _ = queue.close(&pieces[0].url, Refused::Piece, &answer(), HOUR);
        tokio::time::sleep(HOUR / 4).await;
        // Once it breaks off, it is not served any more.
        assert!(queue.may_ask(&pieces[0].url, &served).is_ok());
        assert!(queue.may_ask(&pieces[0].url, &served).is_err());
        queue.put_back(0);
        assert_eq!(
            wait(queue.take(&pieces, &served, &halt).await),
            HOUR * 3 / 4
        );
    }

    #[tokio::test(start_paused = true)]
    async fn another_server_is_still_asked_and_a_key_holds_up_every_piece_of_its_own() {
        let a = "http://a.example/1";
        let pieces = pieces(&[
            ("http://a.example:81/1", None),
            ("http://b.example/1", Some(a)),
        ]);
        let queue = Queue::new(vec![0, 1], 1);
        let (halt, served) = (Cancel::new(), Served::default());
        let _ = queue.close(&url(a), Refused::Piece, &answer(), HOUR);
        assert_eq!(queue.take(&pieces, &served, &halt).await.unwrap(), Some(0));
        let _ = queue.close(&url(a), Refused::Key, &answer(), HOUR);
        // Also for one that gets pieces.
        served.set(Server::of(&pieces[1].url));
        assert_eq!(wait(queue.take(&pieces, &served, &halt).await), HOUR);
    }
}
