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

use tokio::sync::watch;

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
        self.0.send_if_modified(|state| {
            if state.trial.is_some_and(|t| t.holder != Some(worker)) {
                return false;
            }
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

    /// `worker` sends no more requests for now. If it had a trial, somebody
    /// else goes on with it.
    pub(crate) fn let_go(&self, worker: usize) {
        self.0.send_if_modified(|state| match &mut state.trial {
            Some(trial) if trial.holder == Some(worker) => {
                trial.holder = None;
                true
            }
            _ => false,
        });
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
        self.0.borrow().links.iter().map(|l| l.receiving).sum()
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
}
