//! How many pictures are fetched at the same time.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex, PoisonError},
};

use tokio::sync::{OwnedSemaphorePermit, Semaphore};

/// Places for fetches: some for all, and fewer for each host.
#[derive(Debug)]
pub(crate) struct Slots {
    all: Arc<Semaphore>,
    per_host: usize,
    /// The hosts that are being asked or waited for.
    hosts: Mutex<HashMap<String, Arc<Semaphore>>>,
}

/// A place. It is free again when this is dropped.
#[derive(Debug)]
pub(crate) struct Slot {
    _host: OwnedSemaphorePermit,
    _all: OwnedSemaphorePermit,
}

impl Slots {
    pub(crate) fn new(at_once: usize, per_host: usize) -> Self {
        Self {
            all: Arc::new(Semaphore::new(at_once.max(1))),
            per_host: per_host.max(1),
            hosts: Mutex::default(),
        }
    }

    /// Waits for a place. Who asked first gets it first.
    pub(crate) async fn get(&self, host: &str) -> Slot {
        let of_host = {
            let mut hosts = self.hosts.lock().unwrap_or_else(PoisonError::into_inner);
            // Who waits for a host or has a place there holds it as well.
            hosts.retain(|_, places| Arc::strong_count(places) > 1);
            hosts
                .entry(host.to_owned())
                .or_insert_with(|| Arc::new(Semaphore::new(self.per_host)))
                .clone()
        };
        // In this order. A queue for one slow host then takes no places that
        // other hosts could use.
        Slot {
            _host: place(of_host).await,
            _all: place(self.all.clone()).await,
        }
    }
}

async fn place(places: Arc<Semaphore>) -> OwnedSemaphorePermit {
    let place = places.acquire_owned().await;
    place.expect("nobody closes it")
}

#[cfg(test)]
mod tests {
    use std::{
        future::Future,
        pin::{Pin, pin},
        task::{Context, Poll, Waker},
    };

    use super::*;

    /// What `future` has to say right now.
    fn now<F: Future>(future: Pin<&mut F>) -> Option<F::Output> {
        match future.poll(&mut Context::from_waker(Waker::noop())) {
            Poll::Ready(output) => Some(output),
            Poll::Pending => None,
        }
    }

    fn get(slots: &Slots, host: &str) -> Option<Slot> {
        now(pin!(slots.get(host)))
    }

    #[test]
    fn four_at_once_and_two_for_a_host() {
        let slots = Slots::new(4, 2);
        let first = get(&slots, "a").unwrap();
        let _second = get(&slots, "a").unwrap();
        assert!(get(&slots, "a").is_none());
        let _third = get(&slots, "b").unwrap();
        let _fourth = get(&slots, "c").unwrap();
        assert!(get(&slots, "b").is_none());
        assert!(get(&slots, "d").is_none());
        drop(first);
        assert!(get(&slots, "a").is_some());
        assert!(get(&slots, "d").is_some());
    }

    #[test]
    fn a_queue_for_one_host_does_not_hold_up_the_others() {
        let slots = Slots::new(4, 2);
        let _held = [get(&slots, "slow").unwrap(), get(&slots, "slow").unwrap()];
        let mut waiting: Vec<_> = (0..10).map(|_| Box::pin(slots.get("slow"))).collect();
        assert!(waiting.iter_mut().all(|slot| now(slot.as_mut()).is_none()));
        assert!(get(&slots, "other").is_some());
    }

    #[test]
    fn hosts_are_forgotten_when_nobody_asks_them() {
        let slots = Slots::new(4, 2);
        let held = get(&slots, "held").unwrap();
        for n in 0..100 {
            get(&slots, &n.to_string()).unwrap();
        }
        // The held one, and the one that asked last.
        assert_eq!(slots.hosts.lock().unwrap().len(), 2);
        assert!(get(&slots, "held").is_some());
        drop(held);
    }
}
