//! The addresses of peers: which to dial next, and which never again.
//!
//! Plain rules without sockets. Times are counted from the start of the
//! torrent.

use std::collections::{BTreeMap, HashMap};
use std::net::{IpAddr, SocketAddr};
use std::time::Duration;

use crate::PeerId;

/// The most addresses that are kept. Trackers and peers can name any number
/// of them, and no torrent needs more to stay busy.
const MOST: usize = 2_000;

/// The longest pause before an address is dialled again.
const LAST_PAUSE: Duration = Duration::from_secs(60 * 60);

/// An address that fails so often in a row is forgotten. Somebody will name
/// it again if there is still a peer.
const MOST_FAILURES: u32 = 10;

/// So many offences of an IP address have no consequences: others may live
/// behind it as well.
const FREE_OFFENCES: u32 = 2;

/// The first time an IP address is kept out.
const FIRST_PENALTY: Duration = Duration::from_secs(5);

/// How many IP addresses with offences are remembered.
const MOST_OFFENDERS: usize = 1_000;

/// Who named a peer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum PeerSource {
    /// The caller, with the torrent or later.
    Caller,
    /// A tracker.
    Tracker,
    /// The peer itself: it connected to us.
    Incoming,
    /// The distributed hash table. Not for private torrents.
    Dht,
    /// Another peer. Not for private torrents.
    PeerExchange,
}

impl PeerSource {
    /// True if a private torrent (BEP 27) may use it. Its peers come from
    /// its trackers; the caller decides for itself.
    pub(super) fn is_for_private(self) -> bool {
        !matches!(self, Self::Dht | Self::PeerExchange)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    Idle,
    Dialling,
    Connected,
    /// It broke the rules, or it is ourselves.
    Banned,
}

#[derive(Debug)]
struct Entry {
    source: PeerSource,
    state: State,
    /// Attempts in a row that led to nothing.
    failures: u32,
    not_before: Duration,
    /// The order in which addresses came.
    number: u64,
    /// Who was there the last time.
    id: Option<PeerId>,
    /// It had every piece the last time.
    is_seed: bool,
}

/// All addresses of one torrent.
#[derive(Debug, Default)]
pub(super) struct Addresses {
    entries: HashMap<SocketAddr, Entry>,
    added: u64,
    /// The first pause after a failure.
    pause: Duration,
}

/// The address in the one form that is compared, or `None` if nobody can be
/// reached there.
pub(super) fn usable(address: SocketAddr) -> Option<SocketAddr> {
    let ip = address.ip().to_canonical();
    let is_broadcast = matches!(ip, IpAddr::V4(ip) if ip.is_broadcast());
    let usable = address.port() != 0 && !ip.is_unspecified() && !ip.is_multicast() && !is_broadcast;
    usable.then(|| SocketAddr::new(ip, address.port()))
}

impl Addresses {
    /// `pause` is the time before an address is dialled a second time.
    pub(super) fn new(pause: Duration) -> Self {
        Self {
            pause,
            ..Self::default()
        }
    }

    /// Takes an address. False if it was known, cannot be used, or there are
    /// too many.
    pub(super) fn add(&mut self, address: SocketAddr, source: PeerSource) -> bool {
        let Some(address) = usable(address) else {
            return false;
        };
        if self.entries.contains_key(&address) {
            return false;
        }
        if self.entries.len() >= MOST && !self.make_room() {
            return false;
        }
        self.added += 1;
        let entry = Entry {
            source,
            state: State::Idle,
            failures: 0,
            not_before: Duration::ZERO,
            number: self.added,
            id: None,
            is_seed: false,
        };
        self.entries.insert(address, entry);
        true
    }

    /// Forgets the address that failed most often. False if none has failed.
    fn make_room(&mut self) -> bool {
        let idle = self
            .entries
            .iter()
            .filter(|(_, entry)| entry.state == State::Idle && entry.failures > 0);
        let worst = idle.max_by_key(|(_, entry)| (entry.failures, entry.number));
        let Some(worst) = worst.map(|(address, _)| *address) else {
            return false;
        };
        self.entries.remove(&worst);
        true
    }

    /// Up to `how_many` addresses to dial now, the most promising first. They
    /// count as being dialled from here on.
    ///
    /// `may` says no to addresses that are of no use now: it gets the
    /// address, who was there the last time, and whether that was a seed.
    pub(super) fn next(
        &mut self,
        how_many: usize,
        now: Duration,
        mut may: impl FnMut(SocketAddr, Option<PeerId>, bool) -> bool,
    ) -> Vec<SocketAddr> {
        if how_many == 0 {
            return Vec::new();
        }
        let mut ready: Vec<_> = self
            .entries
            .iter()
            .filter(|(_, entry)| entry.state == State::Idle && entry.not_before <= now)
            .map(|(address, entry)| (entry.failures, entry.not_before, entry.number, *address))
            .collect();
        ready.sort_unstable();
        let mut next = Vec::new();
        for (.., address) in ready {
            if next.len() == how_many {
                break;
            }
            if let Some(entry) = self.entries.get_mut(&address)
                && may(address, entry.id, entry.is_seed)
            {
                entry.state = State::Dialling;
                next.push(address);
            }
        }
        next
    }

    /// True if an address could be dialled now or within a short time.
    pub(super) fn has_ready(&self, now: Duration) -> bool {
        self.entries
            .values()
            .any(|entry| entry.state == State::Idle && entry.not_before <= now)
    }

    /// How many addresses there are, without those that are banned.
    pub(super) fn count(&self) -> usize {
        let usable = |entry: &&Entry| entry.state != State::Banned;
        self.entries.values().filter(usable).count()
    }

    pub(super) fn source(&self, address: SocketAddr) -> Option<PeerSource> {
        self.entries.get(&address).map(|entry| entry.source)
    }

    /// Somebody is connected who accepts connections at this address.
    pub(super) fn connected(&mut self, address: SocketAddr, id: PeerId) {
        if let Some(entry) = self.entries.get_mut(&address)
            && entry.state != State::Banned
        {
            entry.state = State::Connected;
            entry.id = Some(id);
        }
    }

    /// Nobody could be reached, or the connection has ended. `was_good` if
    /// it was of use: then the pause is a short one.
    pub(super) fn ended(&mut self, address: SocketAddr, now: Duration, was_good: bool) {
        let Some(entry) = self.entries.get_mut(&address) else {
            return;
        };
        if entry.state == State::Banned {
            return;
        }
        entry.state = State::Idle;
        entry.failures = if was_good { 0 } else { entry.failures + 1 };
        if entry.failures >= MOST_FAILURES {
            self.entries.remove(&address);
            return;
        }
        let doubled = 1 << entry.failures.saturating_sub(1);
        entry.not_before = now + self.pause.saturating_mul(doubled).min(LAST_PAUSE);
    }

    /// We ended the attempt or the connection ourselves, and nobody is to
    /// blame: a pause, or no room.
    pub(super) fn released(&mut self, address: SocketAddr, now: Duration) {
        if let Some(entry) = self.entries.get_mut(&address)
            && entry.state != State::Banned
        {
            entry.state = State::Idle;
            entry.not_before = now;
        }
    }

    /// All attempts were broken off.
    pub(super) fn release_dialled(&mut self, now: Duration) {
        for entry in self.entries.values_mut() {
            if entry.state == State::Dialling {
                entry.state = State::Idle;
                entry.not_before = now;
            }
        }
    }

    pub(super) fn set_seed(&mut self, address: SocketAddr, is_seed: bool) {
        if let Some(entry) = self.entries.get_mut(&address) {
            entry.is_seed = is_seed;
        }
    }

    /// Never dial this one again.
    pub(super) fn ban(&mut self, address: SocketAddr) {
        if let Some(entry) = self.entries.get_mut(&address) {
            entry.state = State::Banned;
        }
    }
}

/// Keeps IP addresses out for a while from which bad peers came again and
/// again. A peer that connects to us has a new port each time, and can give
/// itself a new name.
#[derive(Debug, Default)]
pub(super) struct Offenders {
    /// How often, and until when it is kept out.
    offences: BTreeMap<IpAddr, (u32, Duration)>,
}

impl Offenders {
    /// Somebody at this address broke the rules.
    pub(super) fn note(&mut self, ip: IpAddr, now: Duration) {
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
            *until = now + penalty.min(LAST_PAUSE);
        }
    }

    /// True if nobody is let in from there now.
    pub(super) fn is_out(&self, ip: IpAddr, now: Duration) -> bool {
        self.offences
            .get(&ip)
            .is_some_and(|(_, until)| *until > now)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAUSE: Duration = Duration::from_secs(10);

    const fn at(seconds: u64) -> Duration {
        Duration::from_secs(seconds)
    }

    fn address(port: u16) -> SocketAddr {
        SocketAddr::from(([10, 0, 0, 1], port))
    }

    fn all(_: SocketAddr, _: Option<PeerId>, _: bool) -> bool {
        true
    }

    fn with(ports: impl IntoIterator<Item = u16>) -> Addresses {
        let mut addresses = Addresses::new(PAUSE);
        for port in ports {
            assert!(addresses.add(address(port), PeerSource::Tracker));
        }
        addresses
    }

    #[test]
    fn each_address_is_dialled_once_and_in_order() {
        let mut addresses = with([3, 1, 2]);
        assert!(!addresses.add(address(1), PeerSource::Caller));
        assert_eq!(addresses.source(address(1)), Some(PeerSource::Tracker));
        assert_eq!(addresses.next(2, at(0), all), [address(3), address(1)]);
        assert_eq!(addresses.next(9, at(0), all), [address(2)]);
        assert!(addresses.next(9, at(0), all).is_empty());
        assert!(!addresses.has_ready(at(1_000)));
    }

    #[test]
    fn addresses_nobody_can_be_at_are_refused() {
        let mut addresses = Addresses::new(PAUSE);
        for bad in [
            "10.0.0.1:0",
            "0.0.0.0:5",
            "224.0.0.1:5",
            "[::]:5",
            "255.255.255.255:5",
        ] {
            assert!(
                !addresses.add(bad.parse().unwrap(), PeerSource::Tracker),
                "{bad}"
            );
        }
        // Two ways to write one address.
        assert!(addresses.add("[::ffff:10.0.0.1]:7".parse().unwrap(), PeerSource::Tracker));
        assert!(!addresses.add(address(7), PeerSource::Tracker));
    }

    #[test]
    fn the_pause_grows_until_the_address_is_forgotten() {
        let mut addresses = with([1]);
        let mut now = at(0);
        let mut pauses = Vec::new();
        for _ in 0..MOST_FAILURES {
            assert_eq!(addresses.next(1, now, all), [address(1)]);
            addresses.ended(address(1), now, false);
            let start = now;
            while addresses.count() == 1 && !addresses.has_ready(now) {
                now += at(5);
            }
            pauses.push((now - start).as_secs());
        }
        assert_eq!(pauses, [10, 20, 40, 80, 160, 320, 640, 1280, 2560, 0]);
        assert_eq!(addresses.count(), 0);
        // It may come back.
        assert!(addresses.add(address(1), PeerSource::Tracker));
    }

    #[test]
    fn a_connection_that_was_of_use_clears_the_failures() {
        let mut addresses = with([1, 2]);
        for _ in 0..3 {
            addresses.ended(address(1), at(0), false);
        }
        addresses.connected(address(1), PeerId::new([1; 20]));
        assert_eq!(addresses.next(9, at(100), all), [address(2)]);
        addresses.ended(address(1), at(100), true);
        assert!(!addresses.has_ready(at(109)));
        assert_eq!(addresses.next(9, at(110), all), [address(1)]);
        // Nobody's fault: at once.
        addresses.released(address(1), at(111));
        assert!(addresses.has_ready(at(111)));
    }

    #[test]
    fn a_banned_address_never_comes_back() {
        let mut addresses = with([1]);
        addresses.ban(address(1));
        addresses.ended(address(1), at(0), true);
        addresses.released(address(1), at(0));
        addresses.connected(address(1), PeerId::new([1; 20]));
        assert!(!addresses.add(address(1), PeerSource::Tracker));
        assert!(addresses.next(9, at(1_000_000), all).is_empty());
        assert_eq!(addresses.count(), 0);
    }

    #[test]
    fn the_caller_can_pass_over_some() {
        let mut addresses = with([1, 2, 3]);
        let id = PeerId::new([9; 20]);
        addresses.connected(address(1), id);
        addresses.set_seed(address(1), true);
        addresses.ended(address(1), at(0), true);
        let next = addresses.next(9, at(50), |_, known, is_seed| {
            assert_eq!(known.is_some(), is_seed);
            known != Some(id)
        });
        assert_eq!(next, [address(2), address(3)]);
        assert_eq!(addresses.next(9, at(50), all), [address(1)]);
    }

    #[test]
    fn there_is_an_end_to_what_is_kept() {
        let mut addresses = with(1..=MOST as u16);
        assert!(!addresses.add(address(60_000), PeerSource::Tracker));
        addresses.ended(address(5), at(0), false);
        assert!(addresses.add(address(60_000), PeerSource::Tracker));
        assert_eq!(addresses.count(), MOST);
        assert_eq!(addresses.source(address(5)), None);
    }

    #[test]
    fn an_ip_address_with_many_offences_waits_longer_each_time() {
        let ip = address(1).ip();
        let mut offenders = Offenders::default();
        offenders.note(ip, at(0));
        offenders.note(ip, at(0));
        assert!(!offenders.is_out(ip, at(0)));
        offenders.note(ip, at(0));
        assert!(offenders.is_out(ip, at(4)) && !offenders.is_out(ip, at(5)));
        offenders.note(ip, at(10));
        assert!(offenders.is_out(ip, at(19)) && !offenders.is_out(ip, at(20)));
        for _ in 0..100 {
            offenders.note(ip, at(20));
        }
        assert!(offenders.is_out(ip, at(3_000)) && !offenders.is_out(ip, at(3_620)));

        for number in 0..5_000_u32 {
            offenders.note(IpAddr::from(number.to_be_bytes()), at(0));
        }
        assert!(offenders.offences.len() <= MOST_OFFENDERS);
    }
}
