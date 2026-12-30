//! Speed limits.
//!
//! A [`RateLimiter`] holds one rate in bytes per second. Used on its own
//! ([`RateLimiter::consume`]) it is a token bucket: whatever passes through
//! it together stays under the rate.
//!
//! Several downloads under one limit each take a [`RateShare`]
//! ([`RateLimiter::share`]), and the rate is divided between the shares,
//! not between whatever happens to ask most often:
//!
//! - Every share that wants more than an even part gets an even part. How
//!   many connections a download has, or how large the pieces are in which
//!   its data arrives, makes no difference.
//! - A share that uses less than an even part (a slow server) keeps what it
//!   uses and a little room to grow; the rest goes to the others.
//! - A share that can't use more than so much, because its download has a
//!   limit of its own, can say so ([`RateShare::set_cap`]). It is given no
//!   more than that, and no room to grow beyond it.
//! - A share that is dropped, such as that of a paused download, frees its
//!   part at once.
//!
//! Each share is a token bucket of its own, filled at the part of the rate
//! it is entitled to. The parts never add up to more than the rate, so the
//! total stays under the limit, and to less only if every share is at its
//! cap. They are set again five times a second from what each share used and
//! how long it had to wait.

use std::{
    collections::{HashMap, hash_map::Entry},
    sync::{Arc, Mutex, MutexGuard},
    time::Duration,
};

// The clock of tokio is that of the system, but a test can stop it and set it
// forward, and with it whoever waits here.
use tokio::{sync::Notify, time::Instant};

/// How often the parts are set again from what the shares used. Also the
/// longest a waiting caller sleeps before it looks again, so a change is
/// felt within this time.
const TICK: Duration = Duration::from_millis(200);

/// The share that [`RateLimiter::consume`] debits: everything that passes
/// through the limiter without a share of its own.
const DIRECT: u64 = 0;

/// How long the limiter's own share is kept after its last use.
const DIRECT_REST: Duration = Duration::from_secs(5);

/// A share that used less than its part keeps this much more than it used,
/// so it can speed up; when it uses all of that it is given an even part.
const HEADROOM: f64 = 1.25;

/// A share that had to wait for at least this fraction of the time wants
/// more than it gets.
const HUNGRY: f64 = 0.5;

/// A speed limit in bytes per second, shared by every connection that holds
/// a clone. `0` means unlimited. The rate can change while downloads run
/// (the UI's speed slider).
///
/// Bursts are capped at a quarter second of traffic, so a limit kicks in
/// right away instead of after a large initial burst.
///
/// Downloads that share one limit should each take a [`RateShare`] with
/// [`RateLimiter::share`]: the rate is then divided evenly between them
/// (see the module documentation).
#[derive(Debug, Clone)]
pub struct RateLimiter {
    inner: Arc<Inner>,
}

#[derive(Debug)]
struct Inner {
    state: Mutex<State>,
    /// Wakes waiting callers when the rate or the set of shares changes.
    changed: Notify,
}

/// One download's part of a [`RateLimiter`]. Everything the download
/// receives is passed through [`RateShare::consume`], from all of its
/// connections. Dropping it gives the part back to the other shares.
#[derive(Debug)]
pub struct RateShare {
    limiter: RateLimiter,
    id: u64,
}

impl RateLimiter {
    pub fn new(bytes_per_sec: u64) -> Self {
        Self {
            inner: Arc::new(Inner {
                state: Mutex::new(State::new(bytes_per_sec, Instant::now())),
                changed: Notify::new(),
            }),
        }
    }

    pub fn unlimited() -> Self {
        Self::new(0)
    }

    pub fn rate(&self) -> u64 {
        self.lock().rate
    }

    /// Changes the rate. It applies at once, also to callers that are
    /// waiting; `0` lets everything through.
    pub fn set_rate(&self, bytes_per_sec: u64) {
        self.lock().set_rate(bytes_per_sec, Instant::now());
        self.inner.changed.notify_waiters();
    }

    /// How many bytes have been accounted for since it was made, by everybody
    /// who shares it.
    pub fn accounted(&self) -> u64 {
        self.lock().accounted
    }

    /// Accounts for `bytes` just received and waits as long as needed to stay
    /// under the limit.
    ///
    /// Everything that calls this on one limiter is one share of it. For
    /// several downloads under one limit, see [`RateLimiter::share`].
    pub async fn consume(&self, bytes: u64) {
        self.consume_as(DIRECT, bytes).await;
    }

    /// A part of this limit for one download. The rate is divided evenly
    /// between the shares that want more than an even part.
    pub fn share(&self) -> RateShare {
        let id = self.lock().join(Instant::now());
        self.inner.changed.notify_waiters();
        RateShare {
            limiter: self.clone(),
            id,
        }
    }

    /// Accounts for `bytes` received without waiting: whoever consumes next
    /// waits for them too.
    pub(crate) fn book(&self, bytes: u64) {
        self.lock().debit(DIRECT, bytes, Instant::now());
    }

    async fn consume_as(&self, share: u64, bytes: u64) {
        // The bytes are here already, so they are debited at once. What is
        // left to do is wait until the share has earned them. Giving up the
        // wait (a pause) leaves the books right.
        let Some(mark) = self.lock().debit(share, bytes, Instant::now()) else {
            return;
        };
        loop {
            // Registered before looking, so a change in between isn't missed.
            let changed = self.inner.changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            let Some(wait) = self.lock().wait(share, mark, Instant::now()) else {
                return;
            };
            tokio::select! {
                _ = tokio::time::sleep(wait) => {}
                _ = &mut changed => {}
            }
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.inner.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl Default for RateLimiter {
    fn default() -> Self {
        Self::unlimited()
    }
}

impl RateShare {
    /// Accounts for `bytes` this download just received and waits as long
    /// as needed to keep it within its part of the limit.
    pub async fn consume(&self, bytes: u64) {
        self.limiter.consume_as(self.id, bytes).await;
    }

    /// Says how many bytes per second this download can use at most, because
    /// something else holds it to that; `0` takes this back. What it can't use
    /// is divided between the other shares, at once.
    ///
    /// This only tells how to divide the limit and is no limit itself: as long
    /// as the limiter has none, nobody waits.
    pub fn set_cap(&self, bytes_per_sec: u64) {
        self.limiter
            .lock()
            .set_cap(self.id, bytes_per_sec, Instant::now());
        self.limiter.inner.changed.notify_waiters();
    }

    /// See [`RateLimiter::book`].
    pub(crate) fn book(&self, bytes: u64) {
        self.limiter.lock().debit(self.id, bytes, Instant::now());
    }
}

impl Drop for RateShare {
    fn drop(&mut self) {
        self.limiter.lock().leave(self.id, Instant::now());
        self.limiter.inner.changed.notify_waiters();
    }
}

/// The books of one limiter. No clock of its own: every method is told the
/// time, so the rules can be tested with a clock the test moves.
#[derive(Debug)]
struct State {
    rate: u64,
    /// Up to when the buckets are filled.
    last: Instant,
    /// When the parts were last set from what the shares used.
    measured: Instant,
    next_id: u64,
    members: HashMap<u64, Member>,
    /// All bytes that were ever debited, with or without a limit.
    accounted: u64,
}

/// One share's bucket.
#[derive(Debug)]
struct Member {
    /// Its part of the rate, in bytes per second.
    part: f64,
    /// The most that it can use, in bytes per second. Infinite if it has not
    /// said.
    cap: f64,
    /// Bytes it may have let through by now, counted from its start. Never
    /// more than a burst ahead of `debited`.
    earned: f64,
    /// Bytes it has been asked to let through, counted from its start. A
    /// caller that debited up to some mark may go on once `earned` reaches
    /// that mark, so callers pass in the order they came.
    debited: f64,
    /// Bytes debited since the parts were last measured.
    recent: f64,
    /// Seconds since then during which a caller was waiting.
    waited: f64,
    /// What it uses, in bytes per second, smoothed over about a second.
    usage: f64,
    /// It wants more than it gets (or is new, and may).
    hungry: bool,
    /// Not measured yet.
    new: bool,
    /// Seconds since it was last used, as far as measured.
    idle: f64,
}

impl Member {
    fn new() -> Self {
        Self {
            part: 0.0,
            cap: f64::INFINITY,
            earned: 0.0,
            debited: 0.0,
            recent: 0.0,
            waited: 0.0,
            usage: 0.0,
            hungry: true,
            new: true,
            idle: 0.0,
        }
    }

    /// A quarter second of its part may pass at once.
    fn burst(&self) -> f64 {
        self.part / 4.0
    }

    /// Fills the bucket for `secs` seconds.
    fn fill(&mut self, secs: f64) {
        let debt = self.debited - self.earned;
        if debt > 0.0 && self.part > 0.0 {
            self.waited += secs.min(debt / self.part);
        }
        self.earned = (self.earned + self.part * secs).min(self.debited + self.burst());
    }
}

impl State {
    fn new(rate: u64, now: Instant) -> Self {
        Self {
            rate,
            last: now,
            measured: now,
            next_id: DIRECT,
            members: HashMap::new(),
            accounted: 0,
        }
    }

    /// Brings the buckets up to `now`, and sets the parts again when a tick
    /// has passed.
    fn advance(&mut self, now: Instant) {
        let secs = now.saturating_duration_since(self.last).as_secs_f64();
        self.last = now;
        if self.rate == 0 {
            self.measured = now;
            return;
        }
        for m in self.members.values_mut() {
            m.fill(secs);
        }
        let window = now.saturating_duration_since(self.measured);
        if window >= TICK {
            self.measure(window.as_secs_f64());
            self.measured = now;
            self.divide();
        }
    }

    /// Looks at what each share did since the last tick.
    fn measure(&mut self, window: f64) {
        // Nothing has gone through the limiter itself for a while: stop
        // keeping a part for it. Only where it takes that part from other
        // shares; a limiter used on its own keeps its bucket, and with it
        // the burst it saved while idle.
        let alone = self.members.len() == 1;
        if let Some(m) = self.members.get_mut(&DIRECT) {
            m.idle = if m.recent == 0.0 {
                m.idle + window
            } else {
                0.0
            };
            if !alone && m.idle >= DIRECT_REST.as_secs_f64() && m.debited <= m.earned {
                self.members.remove(&DIRECT);
            }
        }
        for m in self.members.values_mut() {
            let sample = m.recent / window;
            m.usage = if m.new {
                sample
            } else {
                0.7 * m.usage + 0.3 * sample
            };
            m.hungry = m.waited / window >= HUNGRY;
            m.new = false;
            m.recent = 0.0;
            m.waited = 0.0;
        }
    }

    /// Divides the rate between the shares: those that use less than an
    /// even part get what they use and room to grow, the others share the
    /// rest evenly. Nobody gets more than its cap.
    fn divide(&mut self) {
        let count = self.members.len();
        if count == 0 || self.rate == 0 {
            return;
        }
        let rate = self.rate as f64;
        // Even an idle share keeps a little, so its first bytes after a
        // rest don't wait long.
        let floor = rate / (count as f64 * 20.0);
        let wants = self.members.values_mut().map(|m| {
            m.part = 0.0;
            let want = match m.hungry {
                true => f64::INFINITY,
                false => m.usage * HEADROOM + floor,
            };
            (want.min(m.cap), m)
        });
        let left = pour(rate, wants.collect());
        // Nobody wants an even part: what is left over is spread, so that
        // nobody is held back for nothing.
        let rooms = self.members.values_mut().map(|m| (m.cap - m.part, m));
        pour(left, rooms.collect());
    }

    fn set_rate(&mut self, rate: u64, now: Instant) {
        self.advance(now);
        let lifted = rate == 0;
        self.rate = rate;
        self.divide();
        for m in self.members.values_mut() {
            if lifted {
                // Nobody waits any longer, and nothing is owed later.
                m.earned = m.earned.max(m.debited);
            }
            // What was saved under a higher rate is no burst for a lower one.
            m.earned = m.earned.min(m.debited + m.burst());
        }
    }

    fn set_cap(&mut self, id: u64, cap: u64, now: Instant) {
        self.advance(now);
        if let Some(m) = self.members.get_mut(&id) {
            m.cap = match cap {
                0 => f64::INFINITY,
                cap => cap as f64,
            };
            self.divide();
        }
    }

    fn join(&mut self, now: Instant) -> u64 {
        self.advance(now);
        self.next_id += 1;
        self.members.insert(self.next_id, Member::new());
        self.divide();
        self.next_id
    }

    fn leave(&mut self, id: u64, now: Instant) {
        self.advance(now);
        self.members.remove(&id);
        self.divide();
    }

    /// Books `bytes` on `share`. `None`: they may pass at once. Otherwise
    /// the mark to wait for with [`State::wait`].
    fn debit(&mut self, share: u64, bytes: u64, now: Instant) -> Option<f64> {
        self.advance(now);
        self.accounted = self.accounted.saturating_add(bytes);
        if self.rate == 0 {
            return None;
        }
        if let Entry::Vacant(missing) = self.members.entry(share) {
            // The limiter used directly for the first time (or again after
            // a rest), or a share that left while a caller was on its way.
            missing.insert(Member::new());
            self.divide();
        }
        let m = self.members.get_mut(&share)?;
        m.debited += bytes as f64;
        m.recent += bytes as f64;
        (m.earned < m.debited).then_some(m.debited)
    }

    /// How long the caller that debited up to `mark` still has to wait.
    /// `None`: not at all.
    fn wait(&mut self, share: u64, mark: f64, now: Instant) -> Option<Duration> {
        self.advance(now);
        if self.rate == 0 {
            return None;
        }
        let m = self.members.get(&share)?;
        let owed = mark - m.earned;
        if owed <= 0.0 {
            return None;
        }
        // Never longer than a tick: by then the part may have changed.
        let secs = (owed / m.part.max(1.0)).min(TICK.as_secs_f64());
        Some(Duration::from_secs_f64(secs).max(Duration::from_millis(1)))
    }
}

/// Adds `amount` to the parts of these shares, evenly but for those that have
/// less room than that: what they can't take is for the others. Returns what
/// nobody has room for.
fn pour(amount: f64, mut rooms: Vec<(f64, &mut Member)>) -> f64 {
    // Smallest first: once one has room for an even part of what is left, so
    // have all that follow.
    rooms.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut left = amount;
    let mut sharing = rooms.len();
    for (room, member) in rooms {
        let more = room.min(left / sharing as f64);
        member.part += more;
        left -= more;
        sharing -= 1;
    }
    left
}

#[cfg(test)]
mod tests {
    use super::*;

    const KIB: u64 = 1024;
    const MIB: u64 = 1024 * KIB;
    const STEP: Duration = Duration::from_millis(1);

    /// The wait of a caller that debits `bytes` on the limiter itself.
    fn direct(state: &mut State, bytes: u64, now: Instant) -> Duration {
        match state.debit(DIRECT, bytes, now) {
            None => Duration::ZERO,
            Some(mark) => {
                let m = &state.members[&DIRECT];
                Duration::from_secs_f64((mark - m.earned) / m.part)
            }
        }
    }

    #[test]
    fn unlimited_never_waits() {
        let now = Instant::now();
        let mut s = State::new(0, now);
        assert_eq!(direct(&mut s, u64::MAX / 2, now), Duration::ZERO);
        let id = s.join(now);
        assert_eq!(s.debit(id, 1000, now), None);
        s.leave(id, now);
        assert_eq!(s.accounted, u64::MAX / 2 + 1000);
    }

    #[test]
    fn waits_off_debt_at_the_set_rate() {
        let t0 = Instant::now();
        let mut s = State::new(1000, t0);
        // Empty bucket: 500 bytes at 1000 B/s → wait 0.5 s.
        let w = direct(&mut s, 500, t0);
        assert!((w.as_secs_f64() - 0.5).abs() < 1e-6, "{w:?}");
        // The next caller waits for those and its own.
        let w = direct(&mut s, 250, t0);
        assert!((w.as_secs_f64() - 0.75).abs() < 1e-6, "{w:?}");
    }

    #[test]
    fn refills_over_time_up_to_burst() {
        let t0 = Instant::now();
        let mut s = State::new(1000, t0);
        direct(&mut s, 0, t0);
        // 10 s idle refills only up to the 250-byte burst.
        let later = t0 + Duration::from_secs(10);
        assert_eq!(direct(&mut s, 250, later), Duration::ZERO);
        let w = direct(&mut s, 100, later);
        assert!((w.as_secs_f64() - 0.1).abs() < 1e-6, "{w:?}");
    }

    #[test]
    fn rate_can_change_live() {
        let t0 = Instant::now();
        let mut s = State::new(1000, t0);
        let mark = s.debit(DIRECT, 10_000, t0).unwrap();
        // Ten seconds to go at this rate; the caller looks again in a tick.
        assert_eq!(s.wait(DIRECT, mark, t0), Some(TICK));
        // Ten times the rate: a tenth of the time.
        s.set_rate(10_000, t0);
        assert!(
            s.wait(DIRECT, mark, t0 + Duration::from_millis(990))
                .is_some()
        );
        assert_eq!(s.wait(DIRECT, mark, t0 + Duration::from_millis(1001)), None);
        // No limit: nobody waits, and nothing is held against later.
        let mark = s
            .debit(DIRECT, 1_000_000, t0 + Duration::from_secs(2))
            .unwrap();
        s.set_rate(0, t0 + Duration::from_secs(2));
        assert_eq!(s.wait(DIRECT, mark, t0 + Duration::from_secs(2)), None);
        assert_eq!(
            s.debit(DIRECT, 1_000_000, t0 + Duration::from_secs(2)),
            None
        );
        s.set_rate(1000, t0 + Duration::from_secs(3));
        assert_eq!(
            direct(&mut s, 0, t0 + Duration::from_secs(3)),
            Duration::ZERO
        );
    }

    #[test]
    fn a_lower_rate_keeps_no_burst_of_the_higher_one() {
        let t0 = Instant::now();
        let mut s = State::new(1_000_000, t0);
        direct(&mut s, 0, t0);
        // A full burst of 250 000 bytes is saved up, then the rate drops.
        let later = t0 + Duration::from_secs(5);
        s.set_rate(1000, later);
        assert_eq!(direct(&mut s, 250, later), Duration::ZERO);
        assert!(direct(&mut s, 1, later) > Duration::ZERO);
    }

    /// One connection of a simulated download: it debits a chunk, waits
    /// until the chunk is earned, and takes the next as soon as its server
    /// has one.
    struct Conn {
        share: u64,
        chunk: u64,
        /// Bytes per second its server sends at most; `None`: as fast as
        /// they are taken.
        server: Option<f64>,
        mark: Option<f64>,
        next_at: Instant,
    }

    /// Simulated downloads on one limiter, with a clock moved in steps of a
    /// millisecond. Nothing here sleeps or depends on the machine.
    struct Sim {
        state: State,
        now: Instant,
        conns: Vec<Conn>,
        /// Bytes let through, per share.
        passed: HashMap<u64, u64>,
    }

    impl Sim {
        fn new(rate: u64) -> Self {
            let now = Instant::now();
            Self {
                state: State::new(rate, now),
                now,
                conns: Vec::new(),
                passed: HashMap::new(),
            }
        }

        /// A download on `connections` connections receiving `chunk` bytes
        /// at a time.
        fn download(&mut self, connections: usize, chunk: u64, server: Option<f64>) -> u64 {
            let share = self.state.join(self.now);
            for _ in 0..connections {
                self.conns.push(Conn {
                    share,
                    chunk,
                    server,
                    mark: None,
                    next_at: self.now,
                });
            }
            share
        }

        fn stop(&mut self, share: u64) {
            self.conns.retain(|c| c.share != share);
            self.state.leave(share, self.now);
        }

        fn run(&mut self, time: Duration) {
            let end = self.now + time;
            while self.now < end {
                self.now += STEP;
                for c in &mut self.conns {
                    if let Some(mark) = c.mark {
                        if self.state.wait(c.share, mark, self.now).is_some() {
                            continue;
                        }
                        c.mark = None;
                        *self.passed.entry(c.share).or_default() += c.chunk;
                    }
                    if self.now < c.next_at {
                        continue; // the server has nothing yet
                    }
                    if let Some(rate) = c.server {
                        c.next_at = self.now + Duration::from_secs_f64(c.chunk as f64 / rate);
                    }
                    match self.state.debit(c.share, c.chunk, self.now) {
                        Some(mark) => c.mark = Some(mark),
                        None => *self.passed.entry(c.share).or_default() += c.chunk,
                    }
                }
            }
        }

        /// Bytes per second each of `shares` got over the next `time`.
        fn rates(&mut self, shares: &[u64], time: Duration) -> Vec<f64> {
            let before: Vec<u64> = shares
                .iter()
                .map(|s| self.passed.get(s).copied().unwrap_or(0))
                .collect();
            self.run(time);
            shares
                .iter()
                .zip(before)
                .map(|(s, before)| {
                    (self.passed.get(s).copied().unwrap_or(0) - before) as f64 / time.as_secs_f64()
                })
                .collect()
        }
    }

    /// `value` is within `percent` of `target`.
    #[track_caller]
    fn assert_near(value: f64, target: f64, percent: f64) {
        assert!(
            (value - target).abs() <= target * percent / 100.0,
            "{value:.0} is not within {percent}% of {target:.0}"
        );
    }

    const SECONDS: Duration = Duration::from_secs(10);

    #[test]
    fn downloads_get_even_parts_whatever_their_connections_and_chunks() {
        // Eight connections with large chunks, eight with small ones, and a
        // single connection with small ones.
        let mut sim = Sim::new(MIB);
        let a = sim.download(8, 64 * KIB, None);
        let b = sim.download(8, 16 * KIB, None);
        let c = sim.download(1, 4 * KIB, None);
        let rates = sim.rates(&[a, b, c], SECONDS);
        for rate in &rates {
            assert_near(*rate, MIB as f64 / 3.0, 5.0);
        }
        assert_near(rates.iter().sum(), MIB as f64, 3.0);
    }

    #[test]
    fn a_download_that_uses_less_leaves_the_rest_to_the_others() {
        // The stream's server sends 100 KiB/s; an even part would be 341.
        let mut sim = Sim::new(MIB);
        let a = sim.download(8, 64 * KIB, None);
        let b = sim.download(8, 16 * KIB, None);
        let slow = sim.download(1, 4 * KIB, Some(100.0 * KIB as f64));
        sim.run(Duration::from_secs(3)); // time to find out
        let rates = sim.rates(&[a, b, slow], SECONDS);
        assert_near(rates[2], 100.0 * KIB as f64, 5.0);
        let rest = (MIB - 100 * KIB) as f64 / 2.0;
        assert_near(rates[0], rest, 6.0);
        assert_near(rates[1], rest, 6.0);
        // The room kept for the slow one to grow is all that is not used.
        assert_near(rates.iter().sum(), MIB as f64, 5.0);
    }

    #[test]
    fn a_download_that_speeds_up_gets_its_even_part() {
        let mut sim = Sim::new(MIB);
        let a = sim.download(8, 64 * KIB, None);
        let slow = sim.download(1, 4 * KIB, Some(50.0 * KIB as f64));
        sim.run(Duration::from_secs(3));
        // Its server is no longer the limit.
        for c in sim.conns.iter_mut().filter(|c| c.share == slow) {
            c.server = None;
        }
        sim.run(Duration::from_secs(2)); // time to notice
        let rates = sim.rates(&[a, slow], SECONDS);
        assert_near(rates[0], MIB as f64 / 2.0, 5.0);
        assert_near(rates[1], MIB as f64 / 2.0, 5.0);
    }

    #[test]
    fn what_a_share_can_not_use_is_for_the_others() {
        // Its cap in hundredths of the rate. From a half on it is more than an
        // even part, and makes no difference.
        for cap in [1, 10, 30, 35, 38, 40, 45, 49, 50, 80] {
            let mut sim = Sim::new(MIB);
            let capped = sim.download(5, 16 * KIB, None);
            let other = sim.download(5, 16 * KIB, None);
            sim.state.set_cap(capped, MIB * cap / 100, sim.now);
            sim.run(Duration::from_secs(10));
            let rates = sim.rates(&[capped, other], Duration::from_secs(100));
            let part = (MIB * cap.min(50) / 100) as f64;
            assert_near(rates[1], MIB as f64 - part, 1.0);
            // At the smallest cap a chunk takes more than a second.
            assert!(rates[0] < part * 1.02, "{cap}: {rates:?}");
        }
    }

    #[test]
    fn many_shares_with_a_cap_leave_all_but_that() {
        let mut sim = Sim::new(MIB);
        let capped: Vec<u64> = (0..8).map(|_| sim.download(1, 4 * KIB, None)).collect();
        let others = [
            sim.download(8, 64 * KIB, None),
            sim.download(1, 16 * KIB, None),
        ];
        for share in &capped {
            sim.state.set_cap(*share, 10 * KIB, sim.now);
        }
        sim.run(Duration::from_secs(10));
        let rest = (MIB - 80 * KIB) as f64 / 2.0;
        for rate in sim.rates(&others, Duration::from_secs(100)) {
            assert_near(rate, rest, 1.0);
        }
        for rate in sim.rates(&capped, Duration::from_secs(100)) {
            assert_near(rate, 10.0 * KIB as f64, 2.0);
        }
    }

    #[test]
    fn nobody_is_given_more_than_its_cap() {
        let t0 = Instant::now();
        let mut s = State::new(1000, t0);
        let [a, b, c] = [(); 3].map(|()| s.join(t0));
        let parts = |s: &State| [a, b, c].map(|id| s.members[&id].part);
        s.set_cap(a, 100, t0);
        assert_eq!(parts(&s), [100.0, 450.0, 450.0]);
        s.set_cap(b, 200, t0);
        assert_eq!(parts(&s), [100.0, 200.0, 700.0]);
        // With two that want little, what is over is spread as far as the caps.
        for id in [a, b] {
            s.members.get_mut(&id).unwrap().hungry = false;
        }
        s.set_cap(c, 300, t0);
        assert_eq!(parts(&s), [100.0, 200.0, 300.0], "the rest is for nobody");
        s.set_cap(b, 0, t0);
        assert_eq!(parts(&s), [100.0, 600.0, 300.0]);
        // It counts for a rate that is set later too.
        s.set_rate(0, t0);
        s.set_cap(a, 50, t0);
        assert_eq!(s.debit(a, 1_000_000, t0), None, "no limit of its own");
        s.set_rate(2000, t0);
        assert_eq!(parts(&s), [50.0, 1650.0, 300.0]);
    }

    #[test]
    fn a_cap_that_is_taken_back_leaves_an_even_part() {
        let mut sim = Sim::new(MIB);
        let a = sim.download(5, 16 * KIB, None);
        let b = sim.download(5, 16 * KIB, None);
        sim.state.set_cap(a, 100 * KIB, sim.now);
        sim.run(SECONDS);
        sim.state.set_cap(a, 0, sim.now);
        for rate in sim.rates(&[a, b], SECONDS) {
            assert_near(rate, MIB as f64 / 2.0, 5.0);
        }
    }

    #[test]
    fn a_share_that_leaves_frees_its_part_at_once() {
        let mut sim = Sim::new(MIB);
        let a = sim.download(8, 64 * KIB, None);
        let b = sim.download(1, 16 * KIB, None);
        let c = sim.download(8, 16 * KIB, None);
        sim.run(Duration::from_secs(3));
        sim.stop(c);
        let rates = sim.rates(&[a, b], SECONDS);
        assert_near(rates[0], MIB as f64 / 2.0, 5.0);
        assert_near(rates[1], MIB as f64 / 2.0, 5.0);
        // And a newcomer is in from its first second.
        let d = sim.download(1, 16 * KIB, None);
        let rates = sim.rates(&[a, b, d], Duration::from_secs(1));
        assert_near(rates[2], MIB as f64 / 3.0, 15.0);
    }

    #[test]
    fn a_new_rate_is_divided_like_the_old_one() {
        let mut sim = Sim::new(MIB);
        let a = sim.download(8, 64 * KIB, None);
        let b = sim.download(1, 16 * KIB, None);
        sim.run(Duration::from_secs(2));
        sim.state.set_rate(4 * MIB, sim.now);
        let rates = sim.rates(&[a, b], SECONDS);
        assert_near(rates[0], 2.0 * MIB as f64, 5.0);
        assert_near(rates[1], 2.0 * MIB as f64, 5.0);
    }

    #[test]
    fn the_total_never_exceeds_the_rate_by_more_than_the_burst() {
        let mut sim = Sim::new(MIB);
        let shares = [
            sim.download(8, 64 * KIB, None),
            sim.download(3, 16 * KIB, None),
            sim.download(1, 4 * KIB, Some(100.0 * KIB as f64)),
        ];
        let start = sim.now;
        for _ in 0..200 {
            sim.run(Duration::from_millis(50));
            let total: u64 = shares
                .iter()
                .map(|s| sim.passed.get(s).copied().unwrap_or(0))
                .sum();
            let allowed = (sim.now - start).as_secs_f64() * MIB as f64 + MIB as f64 / 4.0;
            assert!(
                total as f64 <= allowed,
                "{total} bytes, {allowed:.0} allowed"
            );
        }
    }

    #[test]
    fn the_limiter_itself_is_a_share_only_while_it_is_used() {
        let t0 = Instant::now();
        let mut s = State::new(1000, t0);
        let id = s.join(t0);
        assert_eq!(s.members[&id].part, 1000.0);
        direct(&mut s, 10, t0);
        assert_eq!(s.members[&id].part, 500.0, "two shares now");
        // Unused for a while, it gives its part back.
        s.advance(t0 + Duration::from_secs(1));
        s.advance(t0 + Duration::from_secs(8));
        s.advance(t0 + Duration::from_secs(16));
        assert!(!s.members.contains_key(&DIRECT));
        assert_eq!(s.members[&id].part, 1000.0);
    }

    #[tokio::test]
    async fn waiting_callers_feel_a_new_rate_at_once() {
        // At 1 B/s this would take hours.
        let limiter = RateLimiter::new(1);
        let share = limiter.share();
        let waiting = tokio::spawn(async move { share.consume(100_000).await });
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!waiting.is_finished());
        limiter.set_rate(0);
        tokio::time::timeout(Duration::from_secs(30), waiting)
            .await
            .expect("released by the new rate")
            .unwrap();
        assert_eq!(limiter.rate(), 0);
    }

    #[tokio::test]
    async fn booked_bytes_make_the_next_caller_wait() {
        let limiter = RateLimiter::new(100_000);
        let share = limiter.share();
        let start = Instant::now();
        share.book(10_000);
        share.consume(0).await;
        // A tenth of a second at this rate.
        assert!(start.elapsed() >= Duration::from_millis(95));
        // Without a limit nothing is owed.
        limiter.set_rate(0);
        share.book(u64::MAX / 2);
        limiter.set_rate(1);
        share.consume(0).await;
    }

    #[tokio::test]
    async fn a_caller_that_stops_waiting_leaves_the_books_right() {
        let limiter = RateLimiter::new(1000);
        let share = limiter.share();
        // Debited, then given up: the bytes still count.
        let gave_up = tokio::time::timeout(Duration::from_millis(20), share.consume(500)).await;
        assert!(gave_up.is_err());
        let debited = limiter.lock().members[&share.id].debited;
        assert_eq!(debited, 500.0);
        drop(share);
        assert!(limiter.lock().members.is_empty());
    }
}
