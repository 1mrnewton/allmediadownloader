//! What the connections of one download are doing right now, per link, and
//! what follows from it when the server refuses one of them.
//!
//! A `403` has two meanings. Most of the time the link has expired. But some
//! servers also answer it to a connection beyond the number they allow. The
//! status is the same, so the difference is made by the other connections:
//! while one of them gets data from the very same link, the link is good.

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
    /// many. Kept for as long as the download runs: it is about the server,
    /// not about one link.
    capped: bool,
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

/// What a `403` stands for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Refusal {
    /// The server allows no more connections. Others are at work.
    Cap,
    /// Nobody is at work, but that doesn't make the link a bad one: the
    /// server is known to cap connections, or nothing has come from this
    /// link yet, which was good a moment ago. It may still be counting a
    /// connection that is closed on our side. Worth asking again before
    /// the link is given up.
    Doubtful,
    /// The link has expired.
    Expired,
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
    /// returned value is dropped.
    pub(crate) fn ask(&self, generation: u64) -> Connection<'_> {
        let mut gone_before = 0;
        self.0.send_modify(|state| {
            let link = state.link_mut(generation);
            link.asking += 1;
            gone_before = link.delivered - u64::from(link.receiving);
        });
        Connection {
            traffic: self,
            generation,
            gone_before,
            receiving: false,
        }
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
            Refusal::Doubtful
        } else {
            Refusal::Expired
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
    /// server can send the headers of an answer and then nothing.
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

    #[test]
    fn a_refusal_beside_a_receiving_connection_is_a_cap() {
        let traffic = Traffic::default();
        let mut first = traffic.ask(0);
        first.received();
        let refused = traffic.ask(0).refused();
        assert_eq!(now(traffic.judge(refused)), Some(Refusal::Cap));
        assert_eq!(traffic.receiving(), 1);
    }

    #[test]
    fn a_request_on_its_way_leaves_it_open() {
        let traffic = Traffic::default();
        let mut first = traffic.ask(0);
        let refused = traffic.ask(0).refused();
        // Sent, but nothing has come: it could be refused as well.
        assert_eq!(now(traffic.judge(refused)), None);
        assert_eq!(traffic.receiving(), 0);
        first.received();
        assert_eq!(now(traffic.judge(refused)), Some(Refusal::Cap));
    }

    #[test]
    fn when_all_are_refused_the_link_has_expired() {
        let traffic = Traffic::default();
        let mut earlier = traffic.ask(0);
        earlier.received();
        drop(earlier);
        let (a, b) = (traffic.ask(0), traffic.ask(0));
        let a = a.refused();
        assert_eq!(now(traffic.judge(a)), None);
        let b = b.refused();
        for refused in [a, b] {
            assert_eq!(now(traffic.judge(refused)), Some(Refusal::Expired));
        }
    }

    #[test]
    fn data_from_another_link_says_nothing_about_this_one() {
        let traffic = Traffic::default();
        let mut fresh = traffic.ask(1);
        fresh.received();
        drop(fresh);
        let mut old = traffic.ask(0);
        old.received();
        let refused = traffic.ask(1).refused();
        assert_eq!(now(traffic.judge(refused)), Some(Refusal::Expired));
        assert_eq!(now(traffic.others_receive()), Some(true));
    }

    #[test]
    fn a_link_nothing_has_come_from_is_asked_again() {
        let traffic = Traffic::default();
        let refused = traffic.ask(0).refused();
        assert_eq!(now(traffic.judge(refused)), Some(Refusal::Doubtful));
    }

    #[test]
    fn a_cap_is_remembered_also_when_the_other_connection_is_done() {
        let traffic = Traffic::default();
        let asked = traffic.ask(0);
        let mut other = traffic.ask(0);
        other.received();
        drop(other);
        assert_eq!(now(traffic.judge(asked.refused())), Some(Refusal::Doubtful));
        // For the download's lifetime, so on the next link too.
        let mut on_next = traffic.ask(1);
        on_next.received();
        drop(on_next);
        let refused = traffic.ask(1).refused();
        assert_eq!(now(traffic.judge(refused)), Some(Refusal::Doubtful));
    }

    #[test]
    fn nobody_receives_when_nobody_is_there() {
        let traffic = Traffic::default();
        assert_eq!(now(traffic.others_receive()), Some(false));
        let asking = traffic.ask(0);
        assert_eq!(now(traffic.others_receive()), None);
        drop(asking);
        assert_eq!(now(traffic.others_receive()), Some(false));
    }
}
