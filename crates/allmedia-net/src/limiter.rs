//! Connection slots per host, and how the downloads on a host share them.
//!
//! Every host has the same number of slots ([`HostLimiter::max_per_host`]). Who
//! gets them is decided here, by turns:
//!
//! - A request that belongs to nothing larger (a page fetch, a probe) asks
//!   with [`HostLimiter::acquire`] and waits until a slot is free.
//! - A download that opens several connections [joins](HostLimiter::join)
//!   the host as a party and asks with [`HostLimiter::acquire_for`]. The
//!   slots are then shared evenly between the parties: with three of them
//!   on a host of 16 slots, each is entitled to five.
//! - A free slot goes to the waiting party that holds the fewest. Among
//!   those that hold none it goes to the one that has been without a
//!   connection longest, however many requests each of them has queued;
//!   otherwise, to the oldest request.
//! - A turn belongs to the party, not to one connection: a party whose only
//!   connection is done before the turn is over goes on with its next
//!   request.
//! - Nothing is taken away by force. A party asks
//!   [`HostLimiter::should_yield`] between two pieces of work and gives a
//!   connection up when the answer is yes: because it holds more than its
//!   share while another party waits for its own, or, on a host with fewer
//!   slots than parties, because its turn is over and another party has
//!   nothing at all.
//!
//! So a download that starts on a busy host has its first connection as
//! soon as one of the others reaches its next check, and its even share
//! soon after. Where there are fewer slots than parties, it waits until a
//! turn is over and the parties that have been without longer were served.
//! When a party leaves, the others take over what it held.

use std::{
    cell::RefCell,
    collections::HashMap,
    future::Future,
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicU64, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use tokio::sync::oneshot;
use url::Url;

use crate::NetError;

/// How long a party keeps a connection that another party is waiting for
/// with none of its own, when the host has fewer slots than parties.
const DEFAULT_TURN: Duration = Duration::from_secs(2);

/// The group of requests that belong to no party. Together they count as
/// one party while any of them holds a slot or waits for one.
const NO_PARTY: u64 = 0;

/// Caps open connections per host (`host:port`) across the whole app, and
/// shares a host's connections fairly between the downloads on it (see the
/// module documentation).
///
/// Cheap to clone; clones share the same limits.
#[derive(Debug, Clone)]
pub struct HostLimiter {
    max_per_host: Arc<AtomicUsize>,
    turn_ms: Arc<AtomicU64>,
    hosts: Arc<Mutex<HashMap<String, Arc<Host>>>>,
}

/// A held connection slot for one host. The slot frees up when this is dropped.
#[derive(Debug)]
pub struct HostPermit {
    host: Arc<Host>,
    group: u64,
}

impl HostLimiter {
    pub fn new(max_per_host: usize) -> Self {
        Self {
            max_per_host: Arc::new(AtomicUsize::new(max_per_host.max(1))),
            turn_ms: Arc::new(AtomicU64::new(DEFAULT_TURN.as_millis() as u64)),
            hosts: Arc::default(),
        }
    }

    pub fn max_per_host(&self) -> usize {
        self.max_per_host.load(Ordering::Relaxed)
    }

    /// Changes the number of slots of every host, for all clones of this
    /// limiter. At least one.
    ///
    /// More of them are given to those who wait at once. Of fewer, no open
    /// connection is closed for: a host that has too many gives no slot away
    /// until enough of them have ended, or were given up for another party
    /// ([`HostLimiter::should_yield`]).
    pub fn set_max_per_host(&self, max: usize) {
        self.max_per_host.store(max.max(1), Ordering::Relaxed);
        // One that is made from here on has the new number. And who asks an
        // older one for a slot is in its queue by the time it is locked here,
        // or comes after that and sees the number too.
        let hosts: Vec<_> = self.hosts().values().cloned().collect();
        for host in hosts {
            let granted = host.lock().dispatch(host.cap(), Instant::now());
            deliver(&host, granted);
        }
    }

    /// Waits until a slot for `url`'s host is free.
    ///
    /// Inside [`HostPermit::offer`] this returns the offered permit instead,
    /// when it is for the same host.
    pub async fn acquire(&self, url: &Url) -> Result<HostPermit, NetError> {
        let host = self.host_for(url)?;
        if let Some(permit) = take_offered(&host) {
            return Ok(permit);
        }
        Ok(acquire(&host, NO_PARTY).await)
    }

    /// Slots currently free for `url`'s host.
    pub fn available(&self, url: &Url) -> Result<usize, NetError> {
        let host = self.host_for(url)?;
        let state = host.lock();
        Ok(host.cap().saturating_sub(state.in_use))
    }

    /// Joins `url`'s host as a party: something that will hold several
    /// connections there for a while, such as one download. From now on the
    /// host's slots are shared evenly between it and the other parties.
    ///
    /// Returns the party's number on that host, for [`acquire_for`],
    /// [`should_yield`] and [`leave`]. A party that is done must leave, or
    /// the others keep its share free for it.
    ///
    /// [`acquire_for`]: HostLimiter::acquire_for
    /// [`should_yield`]: HostLimiter::should_yield
    /// [`leave`]: HostLimiter::leave
    pub fn join(&self, url: &Url) -> Result<u64, NetError> {
        let host = self.host_for(url)?;
        let mut state = host.lock();
        state.next_id += 1;
        let party = state.next_id;
        state.groups.entry(party).or_default().joined = true;
        Ok(party)
    }

    /// Takes `party` off `url`'s host. Connections it still holds stay
    /// counted until they close, but its share goes to the others at once.
    pub fn leave(&self, url: &Url, party: u64) {
        let Ok(host) = self.host_for(url) else {
            return;
        };
        let mut state = host.lock();
        if let Some(group) = state.groups.get_mut(&party) {
            group.joined = false;
        }
        state.forget_if_idle(party);
    }

    /// Waits for a connection slot on `url`'s host for `party` (from
    /// [`HostLimiter::join`] on the same host). Slots are handed out fairly
    /// between the parties of a host, so this can return while requests
    /// that asked earlier still wait.
    ///
    /// Pass the permit to the HTTP client with [`HostPermit::offer`].
    pub async fn acquire_for(&self, url: &Url, party: u64) -> Result<HostPermit, NetError> {
        let host = self.host_for(url)?;
        Ok(acquire(&host, party).await)
    }

    /// Whether `party` should give one of its connections on `url`'s host
    /// up now. Ask between two pieces of work on a connection (two chunks
    /// of a body), and when the answer is `true`, drop that connection's
    /// permit at once and ask for a new one with
    /// [`HostLimiter::acquire_for`] when there is more to do. Each `true`
    /// stands for exactly one connection.
    ///
    /// It is `true` when another party waits for a slot it is entitled to
    /// and this one holds more than its share; or, where the host has fewer
    /// slots than parties, when another party holds nothing and this one's
    /// turn is over. The second also applies when a party has waited a full
    /// turn with nothing because one that holds more than its share does not
    /// give anything up.
    pub fn should_yield(&self, url: &Url, party: u64) -> bool {
        let Ok(host) = self.host_for(url) else {
            return false;
        };
        let now = Instant::now();
        host.lock()
            .should_yield(party, host.cap(), self.turn(), now)
    }

    /// Connections `party` holds on `url`'s host now.
    pub fn held_by(&self, url: &Url, party: u64) -> usize {
        let Ok(host) = self.host_for(url) else {
            return 0;
        };
        let state = host.lock();
        state.groups.get(&party).map_or(0, |g| g.held)
    }

    /// The number of connections each party on `url`'s host is entitled to
    /// now: the host's slots divided by its parties, at least one.
    pub fn share(&self, url: &Url) -> Result<usize, NetError> {
        let host = self.host_for(url)?;
        let state = host.lock();
        Ok(state.share(host.cap()))
    }

    /// The length of a turn, for hosts with fewer slots than parties: how
    /// long a party keeps a connection while another party has none and
    /// waits. Two seconds unless changed. Applies to every host at once.
    pub fn set_turn(&self, turn: Duration) {
        self.turn_ms
            .store(turn.as_millis() as u64, Ordering::Relaxed);
    }

    /// See [`HostLimiter::set_turn`].
    pub fn turn(&self) -> Duration {
        turn_length(&self.turn_ms)
    }

    fn host_for(&self, url: &Url) -> Result<Arc<Host>, NetError> {
        let key = host_key(url)?;
        Ok(self
            .hosts()
            .entry(key)
            .or_insert_with(|| {
                Arc::new(Host {
                    cap: self.max_per_host.clone(),
                    turn_ms: self.turn_ms.clone(),
                    state: Mutex::default(),
                })
            })
            .clone())
    }

    fn hosts(&self) -> MutexGuard<'_, HashMap<String, Arc<Host>>> {
        // A poisoned lock only means another thread panicked mid-insert; the
        // map itself is still usable.
        self.hosts.lock().unwrap_or_else(|e| e.into_inner())
    }
}

tokio::task_local! {
    /// The permit on offer to the request being sent by this task.
    static OFFERED: RefCell<Option<HostPermit>>;
}

impl HostPermit {
    /// Runs `request` with this permit on offer: the first
    /// [`HostLimiter::acquire`] for the same host inside it takes this
    /// permit instead of waiting for another one. That is how a slot a
    /// party waited for reaches the request it is meant for:
    ///
    /// ```no_run
    /// # async fn run(net: allmedia_net::Net, url: allmedia_net::Url) -> Result<(), allmedia_net::NetError> {
    /// let party = net.limiter().join(&url)?;
    /// let permit = net.limiter().acquire_for(&url, party).await?;
    /// let response = permit.offer(net.send_builder(net.get(url.clone()))).await?;
    /// // ... read the response ...
    /// net.limiter().leave(&url, party);
    /// # Ok(()) }
    /// ```
    ///
    /// The response then holds the permit, as always. If nothing takes it
    /// (the request went to another host, or failed first), the slot is
    /// freed when `request` ends.
    pub async fn offer<F: Future>(self, request: F) -> F::Output {
        OFFERED.scope(RefCell::new(Some(self)), request).await
    }
}

impl Drop for HostPermit {
    fn drop(&mut self) {
        let granted = {
            let mut state = self.host.lock();
            let now = Instant::now();
            state.release(self.group, turn_length(&self.host.turn_ms), now);
            state.dispatch(self.host.cap(), now)
        };
        deliver(&self.host, granted);
    }
}

/// The permit on offer in this task, if it is for `host`.
fn take_offered(host: &Arc<Host>) -> Option<HostPermit> {
    OFFERED
        .try_with(|offered| {
            let mut offered = offered.borrow_mut();
            if offered
                .as_ref()
                .is_some_and(|permit| Arc::ptr_eq(&permit.host, host))
            {
                offered.take()
            } else {
                None
            }
        })
        .ok()
        .flatten()
}

/// Waits for a slot on `host` for `group`.
async fn acquire(host: &Arc<Host>, group: u64) -> HostPermit {
    loop {
        let (granted, waiting) = {
            let mut state = host.lock();
            let now = Instant::now();
            let waiting = state.enqueue(group, now);
            (state.dispatch(host.cap(), now), waiting)
        };
        deliver(host, granted);
        let mut waiting = Waiting {
            host,
            seq: waiting.0,
            rx: waiting.1,
            done: false,
        };
        let received = (&mut waiting.rx).await;
        waiting.done = true;
        if let Ok(permit) = received {
            return permit;
        }
        // The sender is only dropped unsent when the request is cancelled,
        // and then nobody is here to see it. Ask again all the same.
    }
}

/// Hands the slots that [`State::dispatch`] gave out to their waiters. Must
/// run outside the host's lock: a waiter that has gone away meanwhile gets
/// its permit back unsent, and dropping that frees the slot again.
fn deliver(host: &Arc<Host>, granted: Vec<Waiter>) {
    for waiter in granted {
        let permit = HostPermit {
            host: host.clone(),
            group: waiter.group,
        };
        let _ = waiter.tx.send(permit);
    }
}

/// A request in the queue. If the caller stops waiting, it leaves the
/// queue, so nobody gives a connection up for it.
struct Waiting<'a> {
    host: &'a Arc<Host>,
    seq: u64,
    rx: oneshot::Receiver<HostPermit>,
    done: bool,
}

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        if !self.done {
            self.host.lock().cancel(self.seq);
            // If a permit was already on its way, it is dropped with `rx`
            // and frees its slot.
        }
    }
}

/// One host's slots.
#[derive(Debug)]
struct Host {
    /// The limiter's, see [`HostLimiter::set_max_per_host`].
    cap: Arc<AtomicUsize>,
    /// The limiter's turn length, see [`HostLimiter::set_turn`].
    turn_ms: Arc<AtomicU64>,
    state: Mutex<State>,
}

impl Host {
    fn cap(&self) -> usize {
        self.cap.load(Ordering::Relaxed)
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        // Nothing panics while the lock is held; if it ever does, the
        // counts are still the best we have.
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

#[derive(Debug, Default)]
struct State {
    /// Slots taken, by anyone.
    in_use: usize,
    next_id: u64,
    next_seq: u64,
    /// The parties by id, and under [`NO_PARTY`] the requests of none.
    groups: HashMap<u64, Group>,
    /// Requests waiting for a slot, oldest first.
    queue: Vec<Waiter>,
}

#[derive(Debug)]
struct Waiter {
    seq: u64,
    group: u64,
    tx: oneshot::Sender<HostPermit>,
}

#[derive(Debug, Default)]
struct Group {
    /// It joined as a party and has not left.
    joined: bool,
    held: usize,
    waiting: usize,
    /// Connections it has agreed to give up and not yet released.
    yielding: usize,
    /// When it last went from no connection to one, other than to go on
    /// with its turn.
    turn_started: Option<Instant>,
    /// Its last connection ended before its turn did, with more requests
    /// waiting: the slot is still its own. Set by [`State::release`] and
    /// cleared by the [`State::dispatch`] that follows it.
    turn_goes_on: bool,
    /// Since when it has been waiting with no connection at all.
    hungry_since: Option<Instant>,
    /// It has held a connection before (so it is no newcomer).
    ever_held: bool,
}

impl Group {
    /// Connections it holds and means to keep.
    fn keeping(&self) -> usize {
        self.held.saturating_sub(self.yielding)
    }
}

impl State {
    /// Parties on the host: every joined one, and one for all other
    /// requests together while there are any.
    fn parties(&self) -> usize {
        self.groups
            .iter()
            .filter(|(id, g)| g.joined || (**id == NO_PARTY && (g.held > 0 || g.waiting > 0)))
            .count()
            .max(1)
    }

    fn share(&self, cap: usize) -> usize {
        (cap / self.parties()).max(1)
    }

    /// Adds a request to the queue.
    fn enqueue(&mut self, group: u64, now: Instant) -> (u64, oneshot::Receiver<HostPermit>) {
        let (tx, rx) = oneshot::channel();
        self.next_seq += 1;
        let seq = self.next_seq;
        self.queue.push(Waiter { seq, group, tx });
        let g = self.groups.entry(group).or_default();
        g.waiting += 1;
        if g.held == 0 && g.hungry_since.is_none() {
            g.hungry_since = Some(now);
        }
        (seq, rx)
    }

    /// Takes a request that stopped waiting out of the queue.
    fn cancel(&mut self, seq: u64) {
        let Some(at) = self.queue.iter().position(|w| w.seq == seq) else {
            return; // already granted
        };
        let waiter = self.queue.remove(at);
        if let Some(g) = self.groups.get_mut(&waiter.group) {
            g.waiting = g.waiting.saturating_sub(1);
            if g.waiting == 0 {
                g.hungry_since = None;
            }
        }
        self.forget_if_idle(waiter.group);
    }

    /// Gives free slots to waiting requests: the group that holds the
    /// fewest first; among those that hold none, one that is in the middle
    /// of its turn, then the one that has been without longest; then the
    /// oldest request. Returns the requests that got one; each is counted
    /// as holding its slot from here on.
    ///
    /// The age of a request alone says nothing about whose turn it is. A
    /// download keeps several queued, so one that has just given its only
    /// slot up usually has the oldest request on the host, and would get
    /// that slot straight back.
    fn dispatch(&mut self, cap: usize, now: Instant) -> Vec<Waiter> {
        let mut granted = Vec::new();
        while self.in_use < cap {
            // `hungry_since` is set for every waiting group that holds
            // nothing, and for no other.
            let standing = |w: &Waiter| {
                self.groups.get(&w.group).map_or((0, true, None), |g| {
                    (g.held, !g.turn_goes_on, g.hungry_since)
                })
            };
            let Some(at) = (0..self.queue.len()).min_by_key(|&i| {
                let w = &self.queue[i];
                (standing(w), w.seq)
            }) else {
                break;
            };
            let waiter = self.queue.remove(at);
            self.in_use += 1;
            let g = self.groups.entry(waiter.group).or_default();
            g.waiting = g.waiting.saturating_sub(1);
            g.held += 1;
            if g.held == 1 && !g.turn_goes_on {
                g.turn_started = Some(now);
            }
            g.turn_goes_on = false;
            g.hungry_since = None;
            g.ever_held = true;
            granted.push(waiter);
        }
        granted
    }

    /// A slot of `group` came back: given up for another party, or because
    /// the connection was done.
    fn release(&mut self, group: u64, turn: Duration, now: Instant) {
        self.in_use = self.in_use.saturating_sub(1);
        if let Some(g) = self.groups.get_mut(&group) {
            let given_up = g.yielding > 0;
            g.held = g.held.saturating_sub(1);
            g.yielding = g.yielding.saturating_sub(1);
            if g.held == 0 && g.waiting > 0 {
                g.hungry_since = Some(now);
                g.turn_goes_on = !given_up
                    && g.turn_started
                        .is_some_and(|started| now.duration_since(started) < turn);
            }
        }
        self.forget_if_idle(group);
    }

    /// Drops the record of a group nobody refers to any more. A party is
    /// kept until it leaves.
    fn forget_if_idle(&mut self, group: u64) {
        if self
            .groups
            .get(&group)
            .is_some_and(|g| !g.joined && g.held == 0 && g.waiting == 0)
        {
            self.groups.remove(&group);
        }
    }

    /// See [`HostLimiter::should_yield`]. A `true` is recorded, so that several
    /// connections asking at once don't all give way for one waiter.
    fn should_yield(&mut self, id: u64, cap: usize, turn: Duration, now: Instant) -> bool {
        let share = self.share(cap);
        let Some(me) = self.groups.get(&id) else {
            return false;
        };
        let keeping = me.keeping();
        if keeping == 0 {
            return false;
        }
        // Slots others are waiting for and entitled to, against slots that
        // are free or already on their way back.
        let wanted: usize = self
            .groups
            .iter()
            .filter(|(other, g)| **other != id && g.held < share)
            .map(|(_, g)| g.waiting.min(share - g.held))
            .sum();
        let coming = cap.saturating_sub(self.in_use)
            + self.groups.values().map(|g| g.yielding).sum::<usize>();
        if wanted <= coming {
            return false;
        }

        let over_share = keeping > share;
        if over_share || self.turn_is_over(id, share, turn, now) {
            if let Some(me) = self.groups.get_mut(&id) {
                me.yielding += 1;
            }
            return true;
        }
        false
    }

    /// With fewer slots than parties, nobody is over its share of one, and
    /// connections change hands by turns instead: a party that has held one
    /// for a full turn gives it to a party that has none.
    ///
    /// The same helps where somebody does hold more than its share but gives
    /// nothing up: a party with nothing waits a turn for it, and then the
    /// others answer.
    fn turn_is_over(&self, id: u64, share: usize, turn: Duration, now: Instant) -> bool {
        let Some(me) = self.groups.get(&id) else {
            return false;
        };
        let since = |t: Option<Instant>| t.map_or(Duration::ZERO, |t| now.duration_since(t));
        if since(me.turn_started) < turn {
            return false;
        }
        // The party whose turn began first goes first. If it doesn't (it
        // may be unable to: a download that can't resume keeps its only
        // connection), the others stop waiting for it after one more turn.
        // Likewise a party above its share goes before one that is not.
        let first_in_line = self
            .groups
            .iter()
            .filter(|(other, g)| **other != id && g.keeping() > 0)
            .all(|(_, g)| g.keeping() <= share && g.turn_started >= me.turn_started);
        self.groups
            .iter()
            .filter(|(other, g)| **other != id && g.held == 0 && g.waiting > 0)
            .any(|(_, g)| {
                let hungry = since(g.hungry_since);
                if g.ever_held {
                    // It had its turn; it waits one before the next.
                    hungry >= turn && (first_in_line || hungry >= turn * 2)
                } else {
                    // A newcomer has had no turn to wait for the end of.
                    first_in_line || hungry >= turn
                }
            })
    }
}

fn turn_length(turn_ms: &AtomicU64) -> Duration {
    Duration::from_millis(turn_ms.load(Ordering::Relaxed))
}

fn host_key(url: &Url) -> Result<String, NetError> {
    let host = url
        .host_str()
        .ok_or_else(|| NetError::NoHost(url.clone()))?;
    let port = url.port_or_known_default().unwrap_or(0);
    Ok(format!("{}:{port}", host.to_ascii_lowercase()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn url(s: &str) -> Url {
        Url::parse(s).unwrap()
    }

    const A: &str = "https://a.example.com/x";

    /// A party on `A`'s host that leaves when dropped.
    struct Party {
        limiter: HostLimiter,
        id: u64,
    }

    fn join(limiter: &HostLimiter) -> Party {
        Party {
            limiter: limiter.clone(),
            id: limiter.join(&url(A)).unwrap(),
        }
    }

    impl Party {
        async fn acquire(&self) -> HostPermit {
            self.limiter.acquire_for(&url(A), self.id).await.unwrap()
        }

        fn should_yield(&self) -> bool {
            self.limiter.should_yield(&url(A), self.id)
        }

        fn held(&self) -> usize {
            self.limiter.held_by(&url(A), self.id)
        }

        fn share(&self) -> usize {
            self.limiter.share(&url(A)).unwrap()
        }
    }

    impl Drop for Party {
        fn drop(&mut self) {
            self.limiter.leave(&url(A), self.id);
        }
    }

    /// Asks `party` for a slot without waiting: the permit, or `None` if it
    /// would have to wait (the request is then withdrawn).
    async fn try_acquire(party: &Party) -> Option<HostPermit> {
        tokio::time::timeout(Duration::from_millis(20), party.acquire())
            .await
            .ok()
    }

    #[tokio::test]
    async fn the_number_of_slots_can_change_at_any_time() {
        let limiter = HostLimiter::new(2);
        let party = join(&limiter);
        let mut held = take(&party, 2).await;
        let mut waiting = Vec::new();
        for _ in 0..3 {
            let (limiter, id) = (limiter.clone(), party.id);
            waiting.push(tokio::spawn(async move {
                limiter.acquire_for(&url(A), id).await.unwrap()
            }));
        }
        while limiter.host_for(&url(A)).unwrap().lock().queue.len() < 3 {
            tokio::task::yield_now().await;
        }

        // Through a clone, and at once: nobody asks again.
        limiter.clone().set_max_per_host(5);
        for waited in waiting {
            held.push(waited.await.unwrap());
        }
        assert_eq!((party.held(), limiter.max_per_host()), (5, 5));

        // Nothing is taken away, and nothing given until enough came back.
        limiter.set_max_per_host(3);
        assert_eq!(party.held(), 5);
        assert_eq!(limiter.available(&url(A)).unwrap(), 0);
        assert!(!party.should_yield());
        for _ in 0..2 {
            held.pop();
            assert!(try_acquire(&party).await.is_none());
        }
        held.pop();
        held.extend(take(&party, 1).await);
        assert_eq!(party.held(), 3);

        // Another party has its share of the new number.
        let other = join(&limiter);
        limiter.set_max_per_host(0);
        assert_eq!((limiter.max_per_host(), other.share()), (1, 1));
    }

    /// Takes `n` slots for `party`; all must be free.
    async fn take(party: &Party, n: usize) -> Vec<HostPermit> {
        let mut permits = Vec::new();
        for _ in 0..n {
            permits.push(try_acquire(party).await.expect("a free slot"));
        }
        permits
    }

    /// A task that waits for one slot of `party` and returns it.
    fn waiter(party: &Arc<Party>) -> tokio::task::JoinHandle<HostPermit> {
        let party = party.clone();
        tokio::spawn(async move { party.acquire().await })
    }

    /// Waits until `done` holds. The tests wait for what they need instead
    /// of sleeping, so a busy machine can't make them fail.
    async fn until(what: &str, done: impl Fn() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(30);
        while !done() {
            assert!(Instant::now() < deadline, "never happened: {what}");
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    }

    /// Waits until `n` requests are queued for `A`'s host.
    async fn queued(limiter: &HostLimiter, n: usize) {
        let host = limiter.host_for(&url(A)).unwrap();
        until("requests reach the queue", || host.lock().queue.len() == n).await;
    }

    /// Drops permits of `party` for as long as it is asked to yield.
    fn yield_all(party: &Party, permits: &mut Vec<HostPermit>) -> usize {
        let mut given = 0;
        while party.should_yield() {
            permits.pop().expect("asked to yield more than it holds");
            given += 1;
        }
        given
    }

    #[tokio::test]
    async fn limits_per_host_independently() {
        let limiter = HostLimiter::new(2);
        let a = url("https://a.example.com/x");
        let b = url("https://b.example.com/x");

        let _p1 = limiter.acquire(&a).await.unwrap();
        let _p2 = limiter.acquire(&a).await.unwrap();
        assert_eq!(limiter.available(&a).unwrap(), 0);
        assert_eq!(
            limiter.available(&b).unwrap(),
            2,
            "other hosts are unaffected"
        );
    }

    #[tokio::test]
    async fn permit_drop_frees_slot() {
        let limiter = HostLimiter::new(1);
        let a = url("https://a.example.com/x");
        let p = limiter.acquire(&a).await.unwrap();
        assert_eq!(limiter.available(&a).unwrap(), 0);
        drop(p);
        assert_eq!(limiter.available(&a).unwrap(), 1);
    }

    #[test]
    fn port_and_case_are_part_of_the_key() {
        assert_eq!(
            host_key(&url("https://EXAMPLE.com/")).unwrap(),
            "example.com:443"
        );
        assert_eq!(
            host_key(&url("http://example.com/")).unwrap(),
            "example.com:80"
        );
        assert_eq!(
            host_key(&url("http://example.com:8080/")).unwrap(),
            "example.com:8080"
        );
    }

    #[test]
    fn rejects_urls_without_host() {
        assert!(matches!(
            host_key(&url("data:text/plain,hi")),
            Err(NetError::NoHost(_))
        ));
    }

    #[test]
    fn zero_is_treated_as_one() {
        assert_eq!(HostLimiter::new(0).max_per_host(), 1);
    }

    #[tokio::test]
    async fn requests_of_no_party_are_served_in_order() {
        let limiter = HostLimiter::new(1);
        let a = url(A);
        let first = limiter.acquire(&a).await.unwrap();

        let order = Arc::new(Mutex::new(Vec::new()));
        let mut tasks = Vec::new();
        for n in 0..3 {
            let (asking, a, order) = (limiter.clone(), a.clone(), order.clone());
            tasks.push(tokio::spawn(async move {
                let permit = asking.acquire(&a).await.unwrap();
                order.lock().unwrap().push(n);
                drop(permit);
            }));
            queued(&limiter, n + 1).await;
        }
        assert!(order.lock().unwrap().is_empty(), "the slot is taken");
        drop(first);
        for task in tasks {
            task.await.unwrap();
        }
        assert_eq!(*order.lock().unwrap(), [0, 1, 2]);
        assert_eq!(limiter.available(&a).unwrap(), 1);
    }

    #[tokio::test]
    async fn a_request_that_stops_waiting_leaves_no_trace() {
        let limiter = HostLimiter::new(1);
        let a = url(A);
        let party = join(&limiter);
        let other = join(&limiter);
        let held = take(&party, 1).await;

        // `other` asks, gives up, and nobody yields for it afterwards.
        assert!(try_acquire(&other).await.is_none());
        limiter.set_turn(Duration::ZERO);
        assert!(!party.should_yield(), "nobody is waiting any more");
        drop(held);
        assert_eq!(limiter.available(&a).unwrap(), 1, "no slot went missing");
        assert_eq!(take(&other, 1).await.len(), 1);
    }

    #[tokio::test]
    async fn a_newcomer_gets_its_share_from_parties_over_theirs() {
        // 16 slots, two downloads on 8 each, a third arrives wanting 8.
        let limiter = HostLimiter::new(16);
        let a = url(A);
        let first = join(&limiter);
        let second = join(&limiter);
        let mut first_permits = take(&first, 8).await;
        let mut second_permits = take(&second, 8).await;
        assert_eq!(first.share(), 8);
        assert!(!first.should_yield() && !second.should_yield());

        let third = Arc::new(join(&limiter));
        assert_eq!(first.share(), 5, "16 slots, three parties");
        assert!(!first.should_yield(), "the newcomer hasn't asked yet");
        let waiting: Vec<_> = (0..8).map(|_| waiter(&third)).collect();
        queued(&limiter, 8).await;

        // Between them they give up exactly the five it is entitled to,
        // neither going below its own five.
        let given = yield_all(&first, &mut first_permits) + yield_all(&second, &mut second_permits);
        assert_eq!(given, 5);
        assert_eq!(third.held(), 5);
        assert!(first.held() >= 5 && second.held() >= 5);
        assert_eq!(first.held() + second.held(), 11);
        assert_eq!(limiter.available(&a).unwrap(), 0);
        // Settled: the third still wants more, but has its share.
        assert!(!first.should_yield() && !second.should_yield() && !third.should_yield());

        // One leaves: what it held goes to those who wait.
        drop(second_permits);
        drop(second);
        assert_eq!(third.share(), 8);
        assert_eq!(third.held(), 8);
        for task in waiting {
            drop(task.await.unwrap());
        }
        assert_eq!(limiter.available(&a).unwrap(), 16 - first_permits.len());
    }

    #[tokio::test]
    async fn one_yield_answers_one_waiter() {
        let limiter = HostLimiter::new(4);
        let first = join(&limiter);
        let mut permits = take(&first, 4).await;
        let second = Arc::new(join(&limiter));
        let one = waiter(&second);
        queued(&limiter, 1).await;

        // Four connections ask at the same moment; one gives way. The
        // second party asked for one slot only, not its share of two.
        assert!(first.should_yield());
        assert!(!first.should_yield());
        assert!(!first.should_yield());
        permits.pop();
        let got = one.await.unwrap();
        assert_eq!((first.held(), second.held()), (3, 1));
        assert!(!first.should_yield(), "nobody waits");
        drop(got);
    }

    #[tokio::test]
    async fn a_party_within_its_share_keeps_its_connections() {
        let limiter = HostLimiter::new(16);
        let small = join(&limiter);
        let big = Arc::new(join(&limiter));
        let _small_permits = take(&small, 2).await;
        let _big_permits = take(&big, 14).await;
        // The big one wants more than is left. The small one is under its
        // share of 8 and gives nothing; the big one doesn't yield to itself.
        let more = waiter(&big);
        queued(&limiter, 1).await;
        assert!(!small.should_yield());
        assert!(!big.should_yield());
        more.abort();
    }

    #[tokio::test]
    async fn a_request_of_no_party_gets_a_slot_from_downloads() {
        // Two downloads fill the host; a page fetch must not wait for one
        // of them to finish.
        let limiter = HostLimiter::new(16);
        let a = url(A);
        let first = join(&limiter);
        let second = join(&limiter);
        let mut first_permits = take(&first, 8).await;
        let mut second_permits = take(&second, 8).await;

        let fetch = {
            let (limiter, a) = (limiter.clone(), a.clone());
            tokio::spawn(async move { limiter.acquire(&a).await.unwrap() })
        };
        queued(&limiter, 1).await;
        let given = yield_all(&first, &mut first_permits) + yield_all(&second, &mut second_permits);
        assert_eq!(given, 1);
        let permit = fetch.await.unwrap();
        // Done: the slot goes back to the download that lent it.
        drop(permit);
        assert_eq!(limiter.available(&a).unwrap(), 1);
        assert_eq!(first.share(), 8, "the fetch no longer counts");
    }

    /// One host's bookkeeping driven by hand, with a clock the test moves:
    /// the rules about turns depend on time, and a real clock on a busy
    /// machine proves nothing about them.
    struct Sim {
        state: State,
        cap: usize,
        turn: Duration,
        start: Instant,
        now: Duration,
    }

    impl Sim {
        fn new(cap: usize, turn: Duration) -> Self {
            Self {
                state: State::default(),
                cap,
                turn,
                start: Instant::now(),
                now: Duration::ZERO,
            }
        }

        fn clock(&self) -> Instant {
            self.start + self.now
        }

        fn wait(&mut self, time: Duration) {
            self.now += time;
        }

        fn join(&mut self) -> u64 {
            self.state.next_id += 1;
            let id = self.state.next_id;
            self.state.groups.entry(id).or_default().joined = true;
            id
        }

        /// `id` asks for a slot and gets it if one is free.
        fn ask(&mut self, id: u64) {
            let now = self.clock();
            self.state.enqueue(id, now);
            self.state.dispatch(self.cap, now);
        }

        /// `id` gives a slot back; whoever is next gets it.
        fn release(&mut self, id: u64) {
            let now = self.clock();
            self.state.release(id, self.turn, now);
            self.state.dispatch(self.cap, now);
        }

        fn should_yield(&mut self, id: u64) -> bool {
            let now = self.clock();
            self.state.should_yield(id, self.cap, self.turn, now)
        }

        fn held(&self, ids: &[u64]) -> Vec<usize> {
            ids.iter().map(|id| self.state.groups[id].held).collect()
        }
    }

    const TURN: Duration = Duration::from_secs(2);
    const MOMENT: Duration = Duration::from_millis(10);

    #[test]
    fn fewer_slots_than_parties_take_turns() {
        let mut host = Sim::new(2, TURN);
        let (a, b, c) = (host.join(), host.join(), host.join());
        host.ask(a);
        host.wait(MOMENT);
        host.ask(b);
        host.wait(MOMENT);
        host.ask(c);
        assert_eq!(host.held(&[a, b, c]), [1, 1, 0]);

        // Nobody holds more than the share of one, and no turn is over.
        assert!(!host.should_yield(a) && !host.should_yield(b));

        // Turns over. The party whose turn began first gives way, and one
        // waiter is answered by one connection.
        host.wait(TURN - MOMENT);
        assert!(!host.should_yield(b), "the first in line goes first");
        assert!(host.should_yield(a));
        assert!(!host.should_yield(b), "one waiter, one yield");
        host.release(a);
        assert_eq!(host.held(&[a, b, c]), [0, 1, 1]);

        // The first wants back in. It just had its turn, so it waits one:
        // the second doesn't hand over at once, though its own turn is old.
        host.ask(a);
        assert!(!host.should_yield(b), "that would be a swap for nothing");
        assert!(!host.should_yield(c), "its turn has just begun");
        host.wait(TURN - MOMENT);
        assert!(!host.should_yield(b));
        host.wait(MOMENT);
        assert!(!host.should_yield(c), "the second is first in line now");
        assert!(host.should_yield(b));
        host.release(b);
        assert_eq!(host.held(&[a, b, c]), [1, 0, 1]);

        // And so on round: each runs two turns and waits one.
        host.ask(b);
        host.wait(TURN);
        assert!(!host.should_yield(a));
        assert!(host.should_yield(c));
        host.release(c);
        assert_eq!(host.held(&[a, b, c]), [1, 1, 0]);
    }

    /// What a download keeps queued: one request per connection it wants.
    const WORKERS: usize = 8;

    /// Lets the parties run for `time`, each with [`WORKERS`] connections
    /// that hold a slot or wait for one, and returns who was given a slot,
    /// in order. A slot given up must go to another party, and to one that
    /// has none if there is one.
    fn run(host: &mut Sim, ids: &[u64], time: Duration) -> Vec<u64> {
        let mut served = Vec::new();
        let end = host.now + time;
        while host.now < end {
            for (i, &id) in ids.iter().enumerate() {
                while host.should_yield(id) {
                    let before = host.held(ids);
                    host.release(id);
                    let after = host.held(ids);
                    let to = (0..ids.len())
                        .find(|&n| after[n] > before[n])
                        .unwrap_or_else(|| panic!("{id} got its own slot back: {before:?}"));
                    let others_have_none = (0..ids.len()).any(|n| n != i && before[n] == 0);
                    assert!(
                        !others_have_none || before[to] == 0,
                        "{before:?}, {after:?}"
                    );
                    served.push(ids[to]);
                    // The connection that closed asks for a new one.
                    host.ask(id);
                }
            }
            host.wait(MOMENT);
        }
        served
    }

    /// A download starts: it joins and asks for all its connections.
    fn start(host: &mut Sim) -> u64 {
        let id = host.join();
        for _ in 0..WORKERS {
            host.ask(id);
        }
        host.wait(MOMENT);
        id
    }

    #[test]
    fn a_slot_goes_round_however_many_requests_each_party_has_queued() {
        let mut host = Sim::new(1, TURN);
        let (a, b, c) = (start(&mut host), start(&mut host), start(&mut host));
        assert_eq!(host.held(&[a, b, c]), [1, 0, 0]);
        let served = run(&mut host, &[a, b, c], TURN * 6 + TURN / 2);
        assert_eq!(served, [b, c, a, b, c, a]);
    }

    #[test]
    fn a_turn_outlasts_the_connections_of_it() {
        // Ranges that take a moment each: the download goes on with the
        // next one until its turn is over. Otherwise it would wait a whole
        // turn of the other one after every moment of its own.
        let mut host = Sim::new(1, TURN);
        let (a, b) = (start(&mut host), start(&mut host));
        host.wait(TURN / 2);
        host.release(a);
        assert_eq!(host.held(&[a, b]), [1, 0]);
        host.ask(a);

        // That did not start a new turn.
        host.wait(TURN / 2);
        host.release(a);
        assert_eq!(host.held(&[a, b]), [0, 1]);

        // A slot given up is not the party's own any more, however short
        // its turn was.
        host.ask(a);
        host.wait(TURN);
        assert!(host.should_yield(b));
        host.turn = TURN * 2;
        host.release(b);
        assert_eq!(host.held(&[a, b]), [1, 0]);
    }

    #[test]
    fn a_newcomer_on_a_full_host_is_next_after_one_turn() {
        // As many downloads as slots, and then one more.
        let mut host = Sim::new(16, TURN);
        let mut ids: Vec<u64> = (0..16).map(|_| start(&mut host)).collect();
        run(&mut host, &ids, TURN * 2);
        assert_eq!(host.held(&ids), [1; 16]);

        let new = start(&mut host);
        ids.push(new);
        let served = run(&mut host, &ids, TURN);
        assert_eq!(served.first(), Some(&new));

        // From then on nobody is left out.
        let served = run(&mut host, &ids, TURN * 40);
        for id in &ids {
            assert!(served.contains(id), "{id} is not in {served:?}");
        }
    }

    #[test]
    fn a_newcomer_waits_for_the_first_in_line_at_most_one_turn() {
        // The first in line never asks whether to yield (a download that
        // can't resume and so keeps its only connection).
        let mut host = Sim::new(2, TURN);
        let (stuck, fair, new) = (host.join(), host.join(), host.join());
        host.ask(stuck);
        host.wait(MOMENT);
        host.ask(fair);
        host.wait(TURN);
        host.ask(new);
        assert!(!host.should_yield(fair), "the other one should go first");
        host.wait(TURN);
        assert!(host.should_yield(fair), "but it isn't waited for for ever");
        host.release(fair);
        assert_eq!(host.held(&[stuck, fair, new]), [1, 0, 1]);

        // The same for a party that has had a turn before: two turns.
        host.ask(fair);
        host.wait(TURN + MOMENT);
        assert!(!host.should_yield(new));
        host.wait(TURN);
        assert!(host.should_yield(new));
    }

    #[test]
    fn a_newcomer_is_served_as_soon_as_a_turn_is_over() {
        let mut host = Sim::new(1, TURN);
        let (a, b) = (host.join(), host.join());
        host.ask(a);
        host.wait(MOMENT);
        host.ask(b);
        // The first holder keeps its connection for one full turn...
        assert!(!host.should_yield(a));
        host.wait(TURN - MOMENT * 2);
        assert!(!host.should_yield(a));
        // ...and then the newcomer doesn't wait a turn of its own.
        host.wait(MOMENT);
        assert!(host.should_yield(a));
    }

    #[test]
    fn a_party_within_its_share_does_not_answer_for_one_above_it() {
        // Room for everyone's share: 16 slots, three parties, five each.
        // The first has been here longest and holds two; the second holds
        // the other fourteen.
        let mut host = Sim::new(16, TURN);
        let (small, big) = (host.join(), host.join());
        for _ in 0..2 {
            host.ask(small);
        }
        host.wait(MOMENT);
        for _ in 0..14 {
            host.ask(big);
        }
        host.wait(TURN * 2);
        let new = host.join();
        host.ask(new);
        assert!(!host.should_yield(small), "it is the big one's to give");
        assert!(host.should_yield(big));
        host.release(big);
        assert_eq!(host.held(&[small, big, new]), [2, 13, 1]);

        // If the big one can't give any (its connections hang), a party
        // with nothing is not left waiting for it for ever.
        let another = host.join();
        host.ask(another);
        host.wait(TURN);
        assert!(host.should_yield(small));
    }

    #[tokio::test]
    async fn an_offered_permit_is_taken_by_the_request_for_its_host() {
        let limiter = HostLimiter::new(1);
        let a = url(A);
        let b = url("https://b.example.com/x");
        let party = join(&limiter);

        // The only slot of the host is the one on offer: `acquire` returns
        // it instead of waiting for a second one that will never come.
        let permit = party.acquire().await;
        let taken = permit
            .offer(async { limiter.acquire(&a).await.unwrap() })
            .await;
        assert_eq!(party.held(), 1, "it still counts as the party's");
        assert_eq!(limiter.available(&a).unwrap(), 0);
        drop(taken);
        assert_eq!(party.held(), 0);

        // A request to another host leaves the offer alone and takes a
        // slot there; the offered one is freed when the request ends.
        let permit = party.acquire().await;
        let other = permit
            .offer(async { limiter.acquire(&b).await.unwrap() })
            .await;
        assert_eq!(limiter.available(&b).unwrap(), 0);
        assert_eq!(limiter.available(&a).unwrap(), 1);
        drop(other);

        // An offer is taken once.
        let permit = party.acquire().await;
        permit
            .offer(async {
                let first = limiter.acquire(&a).await.unwrap();
                let second =
                    tokio::time::timeout(Duration::from_millis(20), limiter.acquire(&a)).await;
                assert!(second.is_err(), "the second request has to wait");
                drop(first);
            })
            .await;
        assert_eq!(limiter.available(&a).unwrap(), 1);
    }

    #[tokio::test]
    async fn a_party_that_left_frees_its_share_but_keeps_its_slots_counted() {
        let limiter = HostLimiter::new(4);
        let a = url(A);
        let first = join(&limiter);
        let second = join(&limiter);
        let permits = take(&second, 2).await;
        assert_eq!(first.share(), 2);
        drop(second);
        assert_eq!(first.share(), 4);
        assert_eq!(limiter.available(&a).unwrap(), 2, "still open");
        drop(permits);
        assert_eq!(limiter.available(&a).unwrap(), 4);
    }
}
