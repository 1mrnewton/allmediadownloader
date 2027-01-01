//! What the connections of one download are doing right now, per link, and
//! what follows from it when the server refuses one of them.
//!
//! A `403` has two meanings. Most of the time the link has expired. But some
//! servers also answer it to a connection beyond the number they allow. The
//! status is the same, so the difference is made by the other connections:
//! while one of them gets data from the very same link, the link is good.
//!
//! When nobody gets data it takes another request or two to tell. One
//! connection sends them, and the others wait for what it finds: this is a
//! [`Trial`]. The first bytes that arrive end it. A fresh link starts with
//! one, so a link that is dead costs two requests and not two per connection.
//!
//! Other servers don't answer a connection too many at all: they hang up. So
//! does a bad line, by chance. A single failure doesn't tell which it was, so
//! nothing is decided. Those that got no answer while another connection gets
//! data take a [`Rest`], and then one of them looks whether there is room. If
//! there is, it was chance, and all of them come back. If not, the next one
//! looks after twice the time.

use std::time::Duration;

use tokio::{sync::watch, time::Instant};

#[derive(Debug, Default, Clone, Copy)]
struct Link {
    /// Requests that are sent and not answered with a body yet.
    asking: u16,
    /// Connections open now that have received body bytes.
    receiving: u16,
    /// All connections that ever received body bytes.
    delivered: u64,
}

#[derive(Debug, Default)]
struct State {
    /// By the link's generation, which counts its refreshes.
    links: Vec<Link>,
    /// The server has refused a connection with `403` for being one too
    /// many. Forgotten when there is a fresh link: a link that expires while
    /// old connections still deliver looks just the same.
    capped: bool,
    /// On while it is open whether the server gives anything at all.
    trial: Option<Trial>,
    /// On while connections stay away that got no answer.
    rest: Option<Rest>,
    /// The one worker that goes on asking when no request gets an answer. The
    /// others rest: a server that allows one connection would only let them
    /// get in each other's way.
    lead: Option<usize>,
}

/// Connections that got no answer stay away for a while.
#[derive(Debug, Clone, Copy)]
struct Rest {
    /// The most connections that received data at the same time while it was
    /// on. One more is a sign that there is room.
    open: u16,
    /// How often no answer came, counting only the first of those that asked
    /// at the same time.
    times: u32,
    /// The time between two looks, and when the next one is.
    wait: Duration,
    until: Instant,
    /// The one that looks now.
    scout: Option<usize>,
}

/// What a connection does that got no answer ([`Traffic::unanswered`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Unanswered {
    /// Leave its range to others and come back later ([`Traffic::rested`]).
    Rest,
    /// Nobody else is there. Ask again.
    GoOn,
}

/// One connection finds out whether requests are answered; the others hold
/// theirs back.
#[derive(Debug, Clone, Copy)]
struct Trial {
    /// The worker that asks. `None`: it has left, and the next one that
    /// would ask takes over.
    holder: Option<usize>,
    /// Requests repeated so far, whatever the link: a fresh one is not
    /// doubted all over again.
    repeats: u32,
    /// The link of the last repeat.
    generation: u64,
    /// Links that got a repeat although `repeats` was used up.
    extra: u32,
}

impl State {
    fn link(&self, generation: u64) -> Link {
        self.links
            .get(generation as usize)
            .copied()
            .unwrap_or_default()
    }

    fn link_mut(&mut self, generation: u64) -> &mut Link {
        let at = generation as usize;
        if self.links.len() <= at {
            self.links.resize(at + 1, Link::default());
        }
        &mut self.links[at]
    }

    fn receiving(&self) -> u16 {
        self.links.iter().map(|link| link.receiving).sum()
    }
}

/// The connections of one download.
#[derive(Debug, Default)]
pub(crate) struct Traffic(watch::Sender<State>);

/// How often a refused request is repeated before the link is given up, if
/// the server is known to cap connections, or has not sent anything for this
/// link yet, which was good a moment ago.
pub(crate) const MAX_REPEATS: u32 = 3;

/// The same for a link that has delivered, on a server that has not shown a
/// cap. It has most likely expired. But one that allows a single connection
/// can't show its cap to a download that uses only one.
const REPEATS_AFTER_DATA: u32 = 1;

/// What a `403` stands for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Refusal {
    /// The server allows no more connections. Others are at work.
    Cap,
    /// Nobody is at work, but that doesn't make the link a bad one: the
    /// server may still be counting a connection that is closed on our side.
    /// Worth asking again, up to `repeats` times in all, before the link is
    /// given up ([`Traffic::doubt`]).
    Doubtful { repeats: u32 },
}

/// What a connection does after a [`Refusal::Doubtful`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Doubt {
    /// Ask again after a wait, which is longer the higher the number.
    Repeat(u32),
    /// Another connection is asking. Wait for it ([`Traffic::turn`]).
    Wait,
    /// Asked often enough: the link has expired.
    Over,
}

/// A connection the server refused with `403`, for [`Traffic::judge`].
#[derive(Debug, Clone, Copy)]
pub(crate) struct Refused {
    pub(crate) generation: u64,
    /// The link's connections that had come and gone before this one asked.
    gone_before: u64,
}

impl Traffic {
    /// Counts a connection from the moment its request is sent until the
    /// returned value is dropped. `None`: `worker` must not send one now,
    /// but wait for its [`turn`](Self::turn).
    pub(crate) fn ask(&self, generation: u64, worker: usize) -> Option<Connection<'_>> {
        let mut asked = None;
        let mut during_rest = false;
        self.0.send_if_modified(|state| {
            if state.trial.is_some_and(|t| t.holder != Some(worker)) {
                return false;
            }
            during_rest = state.rest.is_some();
            let link = state.link_mut(generation);
            link.asking += 1;
            asked = Some(link.delivered - u64::from(link.receiving));
            true
        });
        asked.map(|gone_before| Connection {
            traffic: self,
            generation,
            gone_before,
            receiving: false,
            worker,
            during_rest,
        })
    }

    /// Waits until `worker` may send a request: no trial is on, or it is its
    /// own. One whose holder has left becomes its own.
    pub(crate) async fn turn(&self, worker: usize) {
        loop {
            self.settled(|state| {
                let theirs = state
                    .trial
                    .is_some_and(|t| t.holder.is_some_and(|holder| holder != worker));
                (!theirs).then_some(())
            })
            .await;
            if self.hold(worker) {
                return;
            }
        }
    }

    /// Takes over a trial without a holder. `false`: another worker has it.
    fn hold(&self, worker: usize) -> bool {
        let mut mine = true;
        self.0.send_if_modified(|state| {
            let Some(trial) = &mut state.trial else {
                return false;
            };
            let free = trial.holder.is_none();
            if free {
                trial.holder = Some(worker);
            }
            mine = trial.holder == Some(worker);
            free
        });
        mine
    }

    /// `worker` sends no more requests for now. If it had a trial, or was to
    /// look whether there is room, somebody else goes on with it.
    pub(crate) fn let_go(&self, worker: usize) {
        self.0.send_if_modified(|state| {
            let trial = state.trial.as_mut().map(|trial| &mut trial.holder);
            let scout = state.rest.as_mut().map(|rest| &mut rest.scout);
            let mut had_one = false;
            for held in [trial, scout, Some(&mut state.lead)].into_iter().flatten() {
                had_one |= held.take_if(|holder| *holder == worker).is_some();
            }
            had_one
        });
    }

    /// `worker` sent a request and got nothing: the connection was refused,
    /// broke off, or stayed silent. `wait` says how long a rest is after so
    /// many failures.
    ///
    /// While it is open whether another request gets something, it waits.
    pub(crate) async fn unanswered(
        &self,
        worker: usize,
        wait: impl Fn(u32) -> Duration,
    ) -> Unanswered {
        self.settled(|state| {
            let asking = state.links.iter().any(|link| link.asking > 0);
            let theirs = state.lead.is_some_and(|lead| lead != worker);
            (theirs || !asking || state.receiving() > 0).then_some(())
        })
        .await;
        let mut next = Unanswered::Rest;
        self.0.send_modify(|state| {
            let receiving = state.receiving();
            if receiving == 0 && *state.lead.get_or_insert(worker) == worker {
                next = Unanswered::GoOn;
                return;
            }
            state.lead.take_if(|lead| *lead == worker);
            match &mut state.rest {
                None => {
                    state.rest = Some(Rest {
                        open: receiving,
                        times: 1,
                        wait: wait(1),
                        until: Instant::now() + wait(1),
                        scout: None,
                    });
                }
                Some(rest) if rest.scout == Some(worker) => {
                    rest.scout = None;
                    rest.times = rest.times.saturating_add(1);
                    rest.wait = wait(rest.times);
                    rest.until = Instant::now() + rest.wait;
                }
                // One of those that asked at the same time as the first, or
                // one that lost its place to the one that looked.
                Some(_) => {}
            }
        });
        next
    }

    /// Waits until `worker`, which was told to [`Unanswered::Rest`], may ask
    /// again: because there is room, or to look whether there is.
    pub(crate) async fn rested(&self, worker: usize) {
        let mut changes = self.0.subscribe();
        loop {
            let mut wake = None;
            let mut rested = false;
            self.0.send_if_modified(|state| {
                let Some(rest) = &mut state.rest else {
                    rested = true;
                    return false;
                };
                // Nobody gets anything yet, and one asks for all of them.
                let has_lead = state.lead.is_some() && rest.open == 0;
                if rest.scout.is_some() || has_lead {
                    return false;
                }
                if rest.until > Instant::now() {
                    wake = Some(rest.until);
                    return false;
                }
                rest.scout = Some(worker);
                rested = true;
                true
            });
            if rested {
                return;
            }
            // What changed since the subscription, or since the last round,
            // ends the wait at once. It fails for nobody: the sender is in
            // `self`.
            let changed = changes.changed();
            let _ = match wake {
                Some(until) => tokio::time::timeout_at(until, changed).await,
                None => Ok(changed.await),
            };
        }
    }

    /// `worker` was refused by the link of this generation, and the verdict
    /// was [`Refusal::Doubtful`]. The first one it happens to asks again, up
    /// to `repeats` times.
    ///
    /// A fresh link gets one repeat even when they are used up. Its first
    /// request goes out right behind the last one to the old link, which the
    /// server may still count, so a refusal without a wait says nothing. The
    /// wait is longer with each fresh link, for a server that counts longer.
    pub(crate) fn doubt(&self, worker: usize, generation: u64, repeats: u32) -> Doubt {
        let mut next = Doubt::Wait;
        self.0.send_modify(|state| {
            let trial = state.trial.get_or_insert(Trial {
                holder: None,
                repeats: 0,
                generation,
                extra: 0,
            });
            if *trial.holder.get_or_insert(worker) != worker {
                return;
            }
            next = if trial.repeats < repeats {
                trial.repeats += 1;
                trial.generation = generation;
                Doubt::Repeat(trial.repeats)
            } else if trial.generation != generation {
                trial.extra += 1;
                trial.generation = generation;
                Doubt::Repeat(trial.extra)
            } else {
                Doubt::Over
            };
        });
        next
    }

    /// `worker` got a fresh link. What the old one taught about the server
    /// is forgotten, and the fresh one has to show that it is good before
    /// all connections use it.
    pub(crate) fn refreshed(&self, worker: usize, generation: u64) {
        self.0.send_modify(|state| {
            state.capped = false;
            state.rest = None;
            let trial = state.trial.get_or_insert(Trial {
                holder: None,
                repeats: 0,
                generation,
                extra: 0,
            });
            trial.holder.get_or_insert(worker);
        });
    }

    /// Connections that are open and have received data.
    pub(crate) fn receiving(&self) -> u16 {
        self.0.borrow().receiving()
    }

    /// Whether any connection receives data, whatever its link. While that
    /// is open, because requests are on their way, it waits.
    pub(crate) async fn others_receive(&self) -> bool {
        self.settled(|state| {
            let asking = state.links.iter().any(|l| l.asking > 0);
            let receiving = state.links.iter().any(|l| l.receiving > 0);
            (receiving || !asking).then_some(receiving)
        })
        .await
    }

    /// Tells what the `403` a connection got stands for. It waits for the
    /// answers to the link's other requests if nobody receives data yet:
    /// when several connections start at once, a refusal can arrive before
    /// the first byte of those the server let in.
    pub(crate) async fn judge(&self, refused: Refused) -> Refusal {
        let link = self
            .settled(|state| {
                let link = state.link(refused.generation);
                (link.receiving > 0 || link.asking == 0).then_some(link)
            })
            .await;
        // Also if the other one is done by now: it was there when this one
        // was refused.
        if link.delivered > refused.gone_before {
            self.0.send_modify(|state| state.capped = true);
        }
        if link.receiving > 0 {
            Refusal::Cap
        } else if link.delivered == 0 || self.0.borrow().capped {
            Refusal::Doubtful {
                repeats: MAX_REPEATS,
            }
        } else {
            Refusal::Doubtful {
                repeats: REPEATS_AFTER_DATA,
            }
        }
    }

    /// Waits until `look` finds an answer.
    async fn settled<T>(&self, look: impl Fn(&State) -> Option<T>) -> T {
        let mut changes = self.0.subscribe();
        loop {
            let found = look(&changes.borrow_and_update());
            if let Some(found) = found {
                return found;
            }
            // Can't fail: the sender is in `self`.
            let _ = changes.changed().await;
        }
    }
}

/// One connection, counted for as long as this is alive.
#[derive(Debug)]
pub(crate) struct Connection<'a> {
    traffic: &'a Traffic,
    generation: u64,
    gone_before: u64,
    receiving: bool,
    worker: usize,
    /// Asked while others stayed away.
    during_rest: bool,
}

impl Connection<'_> {
    /// Body bytes have arrived. A connection counts as receiving from here: a
    /// server can send the headers of an answer and then nothing. They end a
    /// trial, too.
    pub(crate) fn received(&mut self) {
        if self.receiving {
            return;
        }
        self.receiving = true;
        self.traffic.0.send_modify(|state| {
            let link = state.link_mut(self.generation);
            link.asking -= 1;
            link.receiving += 1;
            link.delivered += 1;
            if let Some(trial) = state.trial.take()
                && trial.repeats > 0
                && trial.generation == self.generation
            {
                // Refused, and let in a moment later: it was a cap.
                state.capped = true;
            }
            state.lead = None;
            let receiving = state.receiving();
            let Some(rest) = &mut state.rest else {
                return;
            };
            if !self.during_rest || rest.open == 0 {
                // It asked together with those that got nothing, or it is the
                // first that got something at all. Neither says that there is
                // room for more.
                rest.open = rest.open.max(receiving);
                rest.scout.take_if(|scout| *scout == self.worker);
            } else if receiving > rest.open {
                state.rest = None;
            } else if rest.scout == Some(self.worker) {
                // It took the place of one that has just ended.
                rest.scout = None;
                rest.until = Instant::now() + rest.wait;
            }
        });
    }

    /// The server answered with `403`. The connection is over.
    pub(crate) fn refused(self) -> Refused {
        Refused {
            generation: self.generation,
            gone_before: self.gone_before,
        }
    }
}

impl Drop for Connection<'_> {
    fn drop(&mut self) {
        self.traffic.0.send_modify(|state| {
            let link = state.link_mut(self.generation);
            if self.receiving {
                link.receiving -= 1;
            } else {
                link.asking -= 1;
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use std::{
        future::Future,
        pin::pin,
        task::{Context, Poll, Waker},
    };

    use super::*;

    /// The answer that is there without waiting.
    fn now<T>(future: impl Future<Output = T>) -> Option<T> {
        match pin!(future).poll(&mut Context::from_waker(Waker::noop())) {
            Poll::Ready(value) => Some(value),
            Poll::Pending => None,
        }
    }

    fn ask(traffic: &Traffic, generation: u64) -> Connection<'_> {
        traffic.ask(generation, 0).expect("no trial is on")
    }

    const DEAD: Option<Refusal> = Some(Refusal::Doubtful { repeats: 1 });
    const UNSURE: Option<Refusal> = Some(Refusal::Doubtful { repeats: 3 });

    #[test]
    fn a_refusal_beside_a_receiving_connection_is_a_cap() {
        let traffic = Traffic::default();
        let mut first = ask(&traffic, 0);
        first.received();
        let refused = ask(&traffic, 0).refused();
        assert_eq!(now(traffic.judge(refused)), Some(Refusal::Cap));
        assert_eq!(traffic.receiving(), 1);
    }

    #[test]
    fn a_request_on_its_way_leaves_it_open() {
        let traffic = Traffic::default();
        let mut first = ask(&traffic, 0);
        let refused = ask(&traffic, 0).refused();
        // Sent, but nothing has come: it could be refused as well.
        assert_eq!(now(traffic.judge(refused)), None);
        assert_eq!(traffic.receiving(), 0);
        first.received();
        assert_eq!(now(traffic.judge(refused)), Some(Refusal::Cap));
    }

    #[test]
    fn when_all_are_refused_the_link_has_most_likely_expired() {
        let traffic = Traffic::default();
        let mut earlier = ask(&traffic, 0);
        earlier.received();
        drop(earlier);
        let (a, b) = (ask(&traffic, 0), ask(&traffic, 0));
        let a = a.refused();
        assert_eq!(now(traffic.judge(a)), None);
        let b = b.refused();
        for refused in [a, b] {
            assert_eq!(now(traffic.judge(refused)), DEAD);
        }
    }

    #[test]
    fn data_from_another_link_says_nothing_about_this_one() {
        let traffic = Traffic::default();
        let mut fresh = ask(&traffic, 1);
        fresh.received();
        drop(fresh);
        let mut old = ask(&traffic, 0);
        old.received();
        let refused = ask(&traffic, 1).refused();
        assert_eq!(now(traffic.judge(refused)), DEAD);
        assert_eq!(now(traffic.others_receive()), Some(true));
    }

    #[test]
    fn a_link_nothing_has_come_from_is_asked_again() {
        let traffic = Traffic::default();
        let refused = ask(&traffic, 0).refused();
        assert_eq!(now(traffic.judge(refused)), UNSURE);
    }

    #[test]
    fn a_cap_is_remembered_until_there_is_a_fresh_link() {
        let traffic = Traffic::default();
        let asked = ask(&traffic, 0);
        let mut other = ask(&traffic, 0);
        other.received();
        drop(other);
        assert_eq!(now(traffic.judge(asked.refused())), UNSURE);
        traffic.refreshed(0, 1);
        let mut on_next = ask(&traffic, 1);
        on_next.received();
        drop(on_next);
        let refused = ask(&traffic, 1).refused();
        assert_eq!(now(traffic.judge(refused)), DEAD);
    }

    #[test]
    fn one_connection_asks_again_and_the_others_wait() {
        let traffic = Traffic::default();
        assert_eq!(traffic.doubt(7, 0, 3), Doubt::Repeat(1));
        assert_eq!(traffic.doubt(8, 0, 3), Doubt::Wait);
        assert_eq!(now(traffic.turn(7)), Some(()));
        assert_eq!(now(traffic.turn(8)), None);
        assert!(traffic.ask(0, 8).is_none());
        assert_eq!(traffic.doubt(7, 0, 3), Doubt::Repeat(2));

        // The first bytes let everybody in.
        let mut first = traffic.ask(0, 7).unwrap();
        assert_eq!(now(traffic.turn(8)), None);
        first.received();
        assert_eq!(now(traffic.turn(8)), Some(()));
        assert!(traffic.ask(0, 8).is_some());
        // Refused and then let in: the server has a cap.
        drop(first);
        let refused = traffic.ask(0, 8).unwrap().refused();
        assert_eq!(now(traffic.judge(refused)), UNSURE);
    }

    #[test]
    fn a_trial_goes_on_where_its_holder_left_it() {
        let traffic = Traffic::default();
        assert_eq!(traffic.doubt(7, 0, 3), Doubt::Repeat(1));
        assert_eq!(traffic.doubt(7, 0, 3), Doubt::Repeat(2));
        traffic.let_go(8);
        assert_eq!(now(traffic.turn(8)), None, "it was not theirs to give");
        traffic.let_go(7);
        assert!(traffic.ask(0, 8).is_none(), "not before it is theirs");
        assert_eq!(now(traffic.turn(8)), Some(()));
        assert_eq!(now(traffic.turn(9)), None);
        assert_eq!(traffic.doubt(8, 0, 3), Doubt::Repeat(3));
        assert_eq!(traffic.doubt(8, 0, 3), Doubt::Over);
    }

    #[test]
    fn a_fresh_link_is_tried_by_one_and_not_doubted_all_over_again() {
        let traffic = Traffic::default();
        for n in 1..=3 {
            assert_eq!(traffic.doubt(7, 0, 3), Doubt::Repeat(n));
        }
        assert_eq!(traffic.doubt(7, 0, 3), Doubt::Over);
        traffic.refreshed(7, 1);
        assert!(traffic.ask(1, 8).is_none());
        // Once, though, and after a wait that grows with each link.
        assert_eq!(traffic.doubt(7, 1, 3), Doubt::Repeat(1));
        assert_eq!(traffic.doubt(7, 1, 3), Doubt::Over);
        traffic.refreshed(7, 2);
        assert_eq!(traffic.doubt(7, 2, 3), Doubt::Repeat(2));
        assert_eq!(traffic.doubt(7, 2, 3), Doubt::Over);

        // It works after all. That says nothing about a cap.
        traffic.refreshed(7, 3);
        let mut fresh = traffic.ask(3, 7).unwrap();
        fresh.received();
        drop(fresh);
        let refused = traffic.ask(3, 8).unwrap().refused();
        assert_eq!(now(traffic.judge(refused)), DEAD);
        // And the next doubt starts anew.
        assert_eq!(traffic.doubt(8, 3, 1), Doubt::Repeat(1));
        assert_eq!(traffic.doubt(8, 3, 1), Doubt::Over);
    }

    #[test]
    fn nobody_receives_when_nobody_is_there() {
        let traffic = Traffic::default();
        assert_eq!(now(traffic.others_receive()), Some(false));
        let asking = ask(&traffic, 0);
        assert_eq!(now(traffic.others_receive()), None);
        drop(asking);
        assert_eq!(now(traffic.others_receive()), Some(false));
    }

    const HOUR: fn(u32) -> Duration = |_| Duration::from_secs(3600);
    const AT_ONCE: fn(u32) -> Duration = |_| Duration::ZERO;

    /// `workers` ask at the same time, and `open` of them get something.
    fn hung_up<'a>(
        traffic: &'a Traffic,
        workers: std::ops::Range<usize>,
        open: usize,
        wait: fn(u32) -> Duration,
    ) -> Vec<Connection<'a>> {
        let first = workers.start;
        let mut asked: Vec<_> = workers
            .map(|worker| traffic.ask(0, worker).expect("no trial is on"))
            .collect();
        let refused = asked.split_off(open);
        for connection in &mut asked {
            connection.received();
        }
        let count = refused.len();
        drop(refused);
        for worker in (first + open..).take(count) {
            assert_eq!(
                now(traffic.unanswered(worker, wait)),
                Some(Unanswered::Rest)
            );
        }
        asked
    }

    // The wait needs a clock.
    #[tokio::test]
    async fn those_without_an_answer_rest_while_another_receives() {
        let traffic = Traffic::default();
        let _open = hung_up(&traffic, 0..8, 1, HOUR);
        assert_eq!(now(traffic.rested(1)), None);
    }

    #[test]
    fn it_is_left_open_while_another_waits_for_its_answer() {
        let traffic = Traffic::default();
        let mut first = traffic.ask(0, 0).unwrap();
        drop(traffic.ask(0, 1));
        assert_eq!(now(traffic.unanswered(1, HOUR)), None);
        first.received();
        assert_eq!(now(traffic.unanswered(1, HOUR)), Some(Unanswered::Rest));
    }

    // The wait needs a clock.
    #[tokio::test]
    async fn when_nobody_gets_an_answer_one_goes_on() {
        let traffic = Traffic::default();
        for _ in 0..2 {
            assert_eq!(now(traffic.unanswered(3, HOUR)), Some(Unanswered::GoOn));
            assert_eq!(now(traffic.unanswered(4, HOUR)), Some(Unanswered::Rest));
        }
        // It asks for all of them.
        let traffic_at_once = Traffic::default();
        for worker in [3, 4] {
            now(traffic_at_once.unanswered(worker, AT_ONCE));
        }
        assert_eq!(now(traffic_at_once.rested(4)), None);
        traffic_at_once.let_go(3);
        assert_eq!(now(traffic_at_once.rested(4)), Some(()));
        // It is as good as gone, and somebody has to.
        traffic.let_go(3);
        assert_eq!(now(traffic.unanswered(4, HOUR)), Some(Unanswered::GoOn));
        // That it gets something says nothing about a second one.
        traffic.ask(0, 4).unwrap().received();
        assert_eq!(now(traffic.rested(3)), None);
    }

    #[test]
    fn one_looks_and_the_others_come_back_when_there_is_room() {
        let traffic = Traffic::default();
        let _open = hung_up(&traffic, 0..8, 6, AT_ONCE);
        assert_eq!(now(traffic.rested(6)), Some(()));
        assert_eq!(now(traffic.rested(7)), None, "one at a time");
        let mut scout = traffic.ask(0, 6).unwrap();
        assert_eq!(now(traffic.rested(7)), None);
        scout.received();
        assert_eq!(now(traffic.rested(7)), Some(()));
    }

    #[test]
    fn a_place_that_was_only_taken_over_is_no_room() {
        let traffic = Traffic::default();
        let mut open = hung_up(&traffic, 0..8, 3, AT_ONCE);
        assert_eq!(now(traffic.rested(3)), Some(()));
        open.pop();
        let mut scout = traffic.ask(0, 3).unwrap();
        scout.received();
        assert!(traffic.0.borrow().rest.is_some());
        // The next look is another one's.
        assert_eq!(now(traffic.rested(4)), Some(()));
    }

    #[test]
    fn the_looks_become_rarer() {
        let traffic = Traffic::default();
        let _open = hung_up(&traffic, 0..3, 1, AT_ONCE);
        let waits = std::cell::RefCell::new(Vec::new());
        for scout in [1, 2, 1] {
            assert_eq!(now(traffic.rested(scout)), Some(()));
            drop(traffic.ask(0, scout));
            let wait = |times| {
                waits.borrow_mut().push(times);
                Duration::ZERO
            };
            assert_eq!(now(traffic.unanswered(scout, wait)), Some(Unanswered::Rest));
        }
        assert_eq!(*waits.borrow(), [2, 3, 4]);
        // One that leaves with the right to look hands it on.
        assert_eq!(now(traffic.rested(1)), Some(()));
        assert_eq!(now(traffic.rested(2)), None);
        traffic.let_go(1);
        assert_eq!(now(traffic.rested(2)), Some(()));
    }

    // The wait needs a clock.
    #[tokio::test]
    async fn a_fresh_link_ends_the_rest() {
        let traffic = Traffic::default();
        let _open = hung_up(&traffic, 0..3, 1, HOUR);
        assert_eq!(now(traffic.rested(1)), None);
        traffic.refreshed(0, 1);
        assert_eq!(now(traffic.rested(1)), Some(()));
    }
}
