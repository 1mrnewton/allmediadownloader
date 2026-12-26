//! Who is not to be seen again as long as the session runs.
//!
//! All torrents of a session share this: a peer that gives false pieces for
//! one is no better in the next, nor when the same torrent is added again.
//!
//! # What is banned
//!
//! - **The address** at which a bad peer was found, which is an IP address
//!   with a port. It is not dialled again, whoever names it, and a peer that
//!   connects to us and says that it listens there is sent away. Where a
//!   peer only *says* that it listens proves nothing, so nobody can bring a
//!   ban on others with that.
//! - **The peer**, which is its IP address with the name it gave itself.
//!   That is all there is of one that connected to us: its port is a new one
//!   each time. It is neither let in again nor kept when it is dialled.
//!
//! **The same IP address with another port is not banned.** Behind one
//! address can be a household, a school or all the customers of a mobile
//! network, and each client there has its own port. One bad client must not
//! cost us all of them. What would be left open by that is closed by time:
//! after a few bad peers from one IP address nobody is let in from there for
//! a while, which doubles with every further one.

use std::collections::{BTreeMap, HashSet, VecDeque};
use std::net::{IpAddr, SocketAddr};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use tokio::time::Instant;

use crate::PeerId;

/// How many addresses are banned at a time. Then the oldest is forgotten.
/// Each of them has cost us a connection to a bad peer.
const MOST_ADDRESSES: usize = 10_000;

/// How many IP addresses with offences are remembered, and how many peers.
const MOST_OFFENDERS: usize = 1_000;

/// So many offences of an IP address have no consequences: others may live
/// behind it as well.
const FREE_OFFENCES: u32 = 2;

/// The first time an IP address is kept out.
const FIRST_PENALTY: Duration = Duration::from_secs(5);

/// The longest time an IP address is kept out for one offence.
const LAST_PENALTY: Duration = Duration::from_secs(60 * 60);

/// See the [module](self). The lock is held for a look into a list, never
/// while anything is waited for.
#[derive(Debug)]
pub(super) struct Bans {
    started: Instant,
    book: Mutex<Book>,
}

impl Bans {
    /// Nobody is banned.
    pub(super) fn new() -> Self {
        Self {
            started: Instant::now(),
            book: Mutex::default(),
        }
    }

    fn book(&self) -> MutexGuard<'_, Book> {
        self.book.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// This peer broke the rules, or sent a bad piece.
    pub(super) fn offence(&self, ip: IpAddr, id: PeerId) {
        self.book().offence(ip, id, self.started.elapsed());
    }

    /// A bad peer was found at this address.
    pub(super) fn ban(&self, address: SocketAddr) {
        self.book().ban(address);
    }

    /// How many addresses were ever banned. Whoever keeps a list of addresses
    /// can tell by this that it has to be looked through again.
    pub(super) fn count(&self) -> u64 {
        self.book().count
    }

    /// True if a bad peer was found at this address.
    pub(super) fn is_banned(&self, address: SocketAddr) -> bool {
        self.book().addresses.contains(&address)
    }

    /// True if the peer is banned. It goes by the IP address as well, so that
    /// nobody can give a bad name to a peer elsewhere.
    pub(super) fn is_known(&self, ip: IpAddr, id: PeerId) -> bool {
        self.book().is_known(ip, id)
    }

    /// True if nobody is let in from there now.
    pub(super) fn is_out(&self, ip: IpAddr) -> bool {
        self.book().is_out(ip, self.started.elapsed())
    }
}

#[derive(Debug, Default)]
struct Book {
    addresses: HashSet<SocketAddr>,
    /// The same, the latest one last.
    in_order: VecDeque<SocketAddr>,
    /// With those that are forgotten.
    count: u64,
    /// The latest one last.
    peers: VecDeque<(IpAddr, PeerId)>,
    /// How many, and until when the IP address is kept out.
    offences: BTreeMap<IpAddr, (u32, Duration)>,
}

impl Book {
    fn ban(&mut self, address: SocketAddr) {
        if !self.addresses.insert(address) {
            return;
        }
        self.count += 1;
        self.in_order.push_back(address);
        if self.in_order.len() > MOST_ADDRESSES
            && let Some(oldest) = self.in_order.pop_front()
        {
            self.addresses.remove(&oldest);
        }
    }

    /// A peer counts once, however many bad pieces of it turn up.
    fn offence(&mut self, ip: IpAddr, id: PeerId, now: Duration) {
        if self.is_known(ip, id) {
            return;
        }
        if self.peers.len() >= MOST_OFFENDERS {
            self.peers.pop_front();
        }
        self.peers.push_back((ip, id));
        if self.offences.len() >= MOST_OFFENDERS && !self.offences.contains_key(&ip) {
            self.offences.retain(|_, (_, until)| *until > now);
            if self.offences.len() >= MOST_OFFENDERS {
                self.offences.pop_first();
            }
        }
        let (count, until) = self.offences.entry(ip).or_default();
        *count = count.saturating_add(1);
        if let Some(times) = count.checked_sub(FREE_OFFENCES + 1) {
            let penalty = FIRST_PENALTY.saturating_mul(1 << times.min(20));
            *until = now + penalty.min(LAST_PENALTY);
        }
    }

    fn is_known(&self, ip: IpAddr, id: PeerId) -> bool {
        self.peers.contains(&(ip, id))
    }

    fn is_out(&self, ip: IpAddr, now: Duration) -> bool {
        self.offences
            .get(&ip)
            .is_some_and(|(_, until)| *until > now)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const fn at(seconds: u64) -> Duration {
        Duration::from_secs(seconds)
    }

    fn address(port: u16) -> SocketAddr {
        SocketAddr::from(([10, 0, 0, 1], port))
    }

    #[test]
    fn a_ban_is_for_one_port_and_one_name() {
        let (bad, good) = (PeerId::new([1; 20]), PeerId::new([2; 20]));
        let bans = Bans::new();
        bans.ban(address(1));
        bans.offence(address(1).ip(), bad);
        assert!(bans.is_banned(address(1)) && !bans.is_banned(address(2)));
        bans.ban(address(1));
        assert_eq!(bans.count(), 1);
        let elsewhere = IpAddr::from([10, 0, 0, 2]);
        assert!(bans.is_known(address(1).ip(), bad));
        assert!(!bans.is_known(address(1).ip(), good));
        assert!(!bans.is_known(elsewhere, bad));
        // Its neighbours may still come.
        assert!(!bans.is_out(address(1).ip()));
    }

    #[test]
    fn an_ip_address_with_many_offences_waits_longer_each_time() {
        let ip = address(1).ip();
        let id = |number| PeerId::new([number; 20]);
        let mut book = Book::default();
        for _ in 0..10 {
            book.offence(ip, id(1), at(0));
        }
        book.offence(ip, id(2), at(0));
        assert!(!book.is_out(ip, at(0)));
        book.offence(ip, id(3), at(0));
        assert!(book.is_out(ip, at(4)) && !book.is_out(ip, at(5)));
        book.offence(ip, id(4), at(10));
        assert!(book.is_out(ip, at(19)) && !book.is_out(ip, at(20)));
        for number in 100..200 {
            book.offence(ip, id(number), at(20));
        }
        assert!(book.is_out(ip, at(3_000)) && !book.is_out(ip, at(3_620)));
    }

    #[test]
    fn there_is_an_end_to_what_is_remembered() {
        let id = PeerId::new([1; 20]);
        let mut book = Book::default();
        for number in 0..=MOST_ADDRESSES as u32 {
            let ip = IpAddr::from(number.to_be_bytes());
            book.offence(ip, id, at(0));
            book.ban(SocketAddr::new(ip, 1));
            // Twice is once.
            book.ban(SocketAddr::new(ip, 1));
        }
        assert_eq!(book.addresses.len(), MOST_ADDRESSES);
        assert_eq!(book.in_order.len(), MOST_ADDRESSES);
        assert!(!book.addresses.contains(&"0.0.0.0:1".parse().unwrap()));
        assert!(book.addresses.contains(&"0.0.0.1:1".parse().unwrap()));
        assert!(book.offences.len() <= MOST_OFFENDERS);
        assert!(book.peers.len() <= MOST_OFFENDERS);
    }
}
