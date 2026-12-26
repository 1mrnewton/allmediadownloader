//! The addresses of peers: which to dial next, and which never again.
//!
//! Plain rules without sockets. Times are counted from the start of the
//! torrent.
//!
//! Each origin has a [share](PeerSource::share) of the list, so that no liar
//! can fill it, whichever way the lies come in: strangers that connect to us,
//! nodes of the DHT, and other peers have less than half of it together.

use std::cmp::Reverse;
use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::time::Duration;

use crate::PeerId;

/// The most addresses that are kept. Trackers and peers can name any number
/// of them, and no torrent needs more to stay busy.
const MOST: usize = 2_000;

/// The longest pause before an address is dialled again.
const LAST_PAUSE: Duration = Duration::from_secs(60 * 60);

/// An address that somebody trustworthy named is forgotten when it has failed
/// so often in a row.
const MOST_FAILURES: u32 = 10;

/// So many addresses that only a peer itself has named are dialled at a time.
/// Nobody has to be there, and each can keep us waiting for long.
const MOST_CLAIMED: usize = 5;

/// Who named a peer.
///
/// It decides who comes first. Any stranger can claim to listen at many
/// ports, so such addresses are dialled when there are none from a tracker or
/// the caller, and make room for those. What the DHT and other peers say is
/// in between.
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

    /// True if its word still holds when a torrent turns out to be private.
    /// Peers that came by themselves before that can have heard of us
    /// anywhere.
    pub(super) fn is_beyond_doubt(self) -> bool {
        matches!(self, Self::Caller | Self::Tracker)
    }

    /// How much its word counts. More is better.
    fn weight(self) -> u8 {
        match self {
            Self::Incoming => 0,
            Self::Dht | Self::PeerExchange => 1,
            Self::Caller | Self::Tracker => 2,
        }
    }

    /// The most addresses it may have in the list.
    fn share(self) -> usize {
        match self {
            Self::Caller | Self::Tracker => MOST,
            Self::Dht => 400,
            Self::Incoming => 300,
            Self::PeerExchange => 200,
        }
    }

    /// So many attempts that lead to nothing, one after the other, and an
    /// address is forgotten. Somebody will name it again if there is still a
    /// peer. Those that anybody can make up get few.
    fn most_failures(self) -> u32 {
        match self {
            Self::Caller | Self::Tracker | Self::Incoming => MOST_FAILURES,
            Self::Dht => 3,
            Self::PeerExchange => 1,
        }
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
    /// All that is known here was said by a peer that connected to us, and
    /// nobody has found it there. Never while it is being dialled: whoever
    /// answers will show who is there.
    is_claim: bool,
    /// The IP address of the peer that named it, until it has been tried.
    witness: Option<IpAddr>,
}

impl Entry {
    /// Forgets what a peer has only claimed.
    fn drop_claim(&mut self) {
        if std::mem::take(&mut self.is_claim) {
            (self.id, self.is_seed) = (None, false);
        }
    }

    /// True if it can make room for another of the same worth.
    fn is_spent(&self) -> bool {
        self.failures > 0 || self.state == State::Banned
    }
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

    /// Takes an address. True if there is a new one to dial; false if it was
    /// known, cannot be used, or there are too many.
    ///
    /// A known one counts from now on as named by the better of the two
    /// sources. If a peer had only claimed to be there, nothing that peer is
    /// or did counts any more, and the address is like a new one.
    pub(super) fn add(&mut self, address: SocketAddr, source: PeerSource) -> bool {
        let Some(address) = usable(address) else {
            return false;
        };
        if let Some(entry) = self.entries.get_mut(&address) {
            if source.weight() <= entry.source.weight() {
                return false;
            }
            entry.source = source;
            let is_free = entry.is_claim;
            if is_free {
                entry.drop_claim();
                entry.state = State::Idle;
                (entry.failures, entry.not_before) = (0, Duration::ZERO);
            }
            return is_free;
        }
        let has_place = if self.count_of(source) >= source.share() {
            // At the cost of its own.
            self.make_room(|entry| entry.source == source && entry.is_spent())
        } else if self.entries.len() >= MOST {
            let weight = source.weight();
            self.make_room(|entry| {
                let other = entry.source.weight();
                other < weight || other == weight && entry.is_spent()
            })
        } else {
            true
        };
        if !has_place {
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
            is_claim: false,
            witness: None,
        };
        self.entries.insert(address, entry);
        true
    }

    /// How many addresses count as named by `source`.
    fn count_of(&self, source: PeerSource) -> usize {
        let is_same = |entry: &&Entry| entry.source == source;
        self.entries.values().filter(is_same).count()
    }

    /// Forgets the addresses of all other sources.
    pub(super) fn keep(&mut self, is_welcome: impl Fn(PeerSource) -> bool) {
        self.entries.retain(|_, entry| is_welcome(entry.source));
    }

    /// How many of them have not been dialled yet.
    pub(super) fn waiting(&self, source: PeerSource) -> usize {
        let is_waiting = |entry: &&Entry| entry.source == source && entry.state == State::Idle;
        self.entries.values().filter(is_waiting).count()
    }

    /// Remembers that a peer at this IP address has named an address.
    pub(super) fn set_witness(&mut self, address: SocketAddr, witness: IpAddr) {
        if let Some(entry) = self.entries.get_mut(&address) {
            entry.witness = Some(witness);
        }
    }

    /// Who has named an address that was just tried. It is told once.
    pub(super) fn take_witness(&mut self, address: SocketAddr) -> Option<IpAddr> {
        self.entries.get_mut(&address)?.witness.take()
    }

    /// Forgets the addresses that nobody but a peer at this IP address has
    /// named and that were not tried yet.
    pub(super) fn disown(&mut self, witness: IpAddr) {
        self.entries.retain(|_, entry| {
            entry.source != PeerSource::PeerExchange
                || entry.witness != Some(witness)
                || entry.state != State::Idle
        });
    }

    /// Forgets one of the addresses that `may_go`: the one whose source
    /// counts least, and among those the one that failed most often. One that
    /// is in use stays. False if there is none.
    fn make_room(&mut self, may_go: impl Fn(&Entry) -> bool) -> bool {
        let useless = self.entries.iter().filter(|(_, entry)| {
            // Those that are banned go as well, or strangers could fill the
            // list by breaking the rules.
            matches!(entry.state, State::Idle | State::Banned) && may_go(entry)
        });
        let worst = useless.max_by_key(|(_, entry)| {
            let is_idle = entry.state == State::Idle;
            let weight = Reverse(entry.source.weight());
            (is_idle, weight, entry.failures, entry.number)
        });
        let Some(worst) = worst.map(|(address, _)| *address) else {
            return false;
        };
        self.entries.remove(&worst);
        true
    }

    /// Up to `how_many` addresses to dial now, those from the best sources
    /// first and among them the most promising. They count as being dialled
    /// from here on.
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
            .map(|(address, entry)| {
                let weight = Reverse(entry.source.weight());
                // One where somebody was found before is better than one
                // that nobody has tried.
                let is_unknown = entry.id.is_none();
                let order = (entry.failures, is_unknown, entry.not_before, entry.number);
                (weight, order, *address)
            })
            .collect();
        ready.sort_unstable();
        let mut claimed = self.claimed_dials();
        let mut next = Vec::new();
        for (.., address) in ready {
            if next.len() == how_many {
                break;
            }
            if let Some(entry) = self.entries.get_mut(&address)
                && (entry.source != PeerSource::Incoming || claimed < MOST_CLAIMED)
                && may(address, entry.id, entry.is_seed)
            {
                claimed += usize::from(entry.source == PeerSource::Incoming);
                entry.state = State::Dialling;
                entry.drop_claim();
                next.push(address);
            }
        }
        next
    }

    /// How many addresses that only a peer itself has named are being dialled.
    fn claimed_dials(&self) -> usize {
        let is_claimed =
            |entry: &&Entry| entry.state == State::Dialling && entry.source == PeerSource::Incoming;
        self.entries.values().filter(is_claimed).count()
    }

    /// How many attempts are under way to each IP address.
    pub(super) fn dials_per_ip(&self) -> HashMap<IpAddr, usize> {
        let mut dials = HashMap::new();
        for (address, entry) in &self.entries {
            if entry.state == State::Dialling {
                *dials.entry(address.ip()).or_default() += 1;
            }
        }
        dials
    }

    /// True if [`next`](Self::next) would give an address, if there were room
    /// for one.
    pub(super) fn has_ready(
        &self,
        now: Duration,
        mut may: impl FnMut(SocketAddr, Option<PeerId>, bool) -> bool,
    ) -> bool {
        let is_claimed_full = self.claimed_dials() >= MOST_CLAIMED;
        self.entries.iter().any(|(address, entry)| {
            entry.state == State::Idle
                && entry.not_before <= now
                && !(is_claimed_full && entry.source == PeerSource::Incoming)
                && may(*address, entry.id, entry.is_seed)
        })
    }

    /// How many addresses there are, without those that are banned.
    pub(super) fn count(&self) -> usize {
        let usable = |entry: &&Entry| entry.state != State::Banned;
        self.entries.values().filter(usable).count()
    }

    pub(super) fn source(&self, address: SocketAddr) -> Option<PeerSource> {
        self.entries.get(&address).map(|entry| entry.source)
    }

    /// A peer that connected to us says that it accepts connections at this
    /// address, which nobody else has named. As long as that is so, it is not
    /// dialled while the peer is there, nor after the peer broke the rules.
    pub(super) fn claimed(&mut self, address: SocketAddr, id: PeerId) {
        if let Some(entry) = self.entries.get_mut(&address)
            && entry.state == State::Idle
        {
            entry.state = State::Connected;
            entry.id = Some(id);
            entry.is_claim = true;
        }
    }

    /// True if all that is known of the address is what a peer has claimed.
    pub(super) fn is_claim(&self, address: SocketAddr) -> bool {
        self.entries
            .get(&address)
            .is_some_and(|entry| entry.is_claim)
    }

    /// Somebody was dialled at this address and is connected.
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
        if entry.failures >= entry.source.most_failures() {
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

    /// The same for all that somebody else knows to be bad.
    pub(super) fn ban_where(&mut self, is_bad: impl Fn(SocketAddr) -> bool) {
        for (address, entry) in &mut self.entries {
            if is_bad(*address) {
                entry.state = State::Banned;
            }
        }
    }

    /// Never dial a peer again of which only the IP address and the name are
    /// known, because it connected to us. Where it says that it listens
    /// proves nothing, but whoever was found there under this name does.
    /// Where an attempt is under way, whoever answers is asked for the name.
    pub(super) fn ban_peer(&mut self, ip: IpAddr, id: PeerId) {
        for (address, entry) in &mut self.entries {
            let is_there = address.ip() == ip && entry.id == Some(id);
            if is_there && entry.state != State::Dialling {
                entry.state = State::Banned;
            }
        }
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
        assert!(!addresses.has_ready(at(1_000), all));
    }

    #[test]
    fn attempts_are_counted_for_each_ip_address() {
        let mut addresses = with(1..=4);
        let elsewhere = SocketAddr::from(([10, 0, 0, 2], 1));
        addresses.add(elsewhere, PeerSource::Caller);
        assert!(addresses.dials_per_ip().is_empty());
        assert_eq!(addresses.next(9, at(0), all).len(), 5);
        // One is there, one is not, and for one there was no room.
        addresses.connected(address(1), PeerId::new([1; 20]));
        addresses.ended(address(2), at(0), false);
        addresses.released(address(3), at(0));
        let dials = [(address(4).ip(), 1), (elsewhere.ip(), 1)];
        assert_eq!(addresses.dials_per_ip(), HashMap::from(dials));
        addresses.release_dialled(at(0));
        assert!(addresses.dials_per_ip().is_empty());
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
            while addresses.count() == 1 && !addresses.has_ready(now, all) {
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
        assert!(!addresses.has_ready(at(109), all));
        assert_eq!(addresses.next(9, at(110), all), [address(1)]);
        // Nobody's fault: at once.
        addresses.released(address(1), at(111));
        assert!(addresses.has_ready(at(111), all));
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
    fn banned_addresses_take_no_place() {
        let mut addresses = Addresses::new(PAUSE);
        let share = PeerSource::PeerExchange.share() as u16;
        for port in 1..=share {
            assert!(addresses.add(address(port), PeerSource::PeerExchange));
        }
        assert!(!addresses.add(address(1_000), PeerSource::PeerExchange));
        addresses.ban_where(|address| address.port() > 1);
        assert_eq!(addresses.waiting(PeerSource::PeerExchange), 1);
        assert_eq!(addresses.next(9, at(0), all), [address(1)]);
        assert!(!addresses.has_ready(at(1_000), all));
        assert!(addresses.add(address(1_000), PeerSource::PeerExchange));
        assert!(addresses.has_ready(at(0), all));
    }

    #[test]
    fn a_peer_is_banned_where_it_was_found_and_nowhere_else() {
        let (bad, good) = (PeerId::new([1; 20]), PeerId::new([2; 20]));
        let mut addresses = with(1..=4);
        let elsewhere = SocketAddr::from(([10, 0, 0, 2], 1));
        addresses.add(elsewhere, PeerSource::Tracker);
        for (address, id) in [
            (address(1), bad),
            (address(2), good),
            (address(3), bad),
            (elsewhere, bad),
        ] {
            addresses.connected(address, id);
            addresses.released(address, at(0));
        }
        addresses.ban_peer(address(1).ip(), bad);
        // Nobody knows who is at the fourth.
        let next = addresses.next(9, at(0), all);
        assert_eq!(next, [address(2), elsewhere, address(4)]);
    }

    #[test]
    fn a_claim_neither_holds_nor_bans_what_others_name() {
        let (stranger, good) = (PeerId::new([1; 20]), PeerId::new([2; 20]));
        let there = address(1);
        let claimed = || {
            let mut addresses = Addresses::new(PAUSE);
            assert!(addresses.add(there, PeerSource::Incoming));
            addresses.claimed(there, stranger);
            addresses.set_seed(there, true);
            assert!(addresses.is_claim(there));
            addresses
        };
        let is_unknown =
            |_: SocketAddr, id: Option<PeerId>, is_seed: bool| id.is_none() && !is_seed;
        for source in [
            PeerSource::Caller,
            PeerSource::Tracker,
            PeerSource::Dht,
            PeerSource::PeerExchange,
        ] {
            // The stranger is there, or it broke the rules, or it has left.
            for fate in 0..4 {
                let mut addresses = claimed();
                match fate {
                    0 => {}
                    1 => addresses.ban(there),
                    2 => addresses.ban_peer(there.ip(), stranger),
                    _ => addresses.ended(there, at(0), false),
                }
                assert!(!addresses.has_ready(at(0), all));
                // Another stranger changes nothing.
                assert!(!addresses.add(there, PeerSource::Incoming));
                assert!(!addresses.has_ready(at(0), all));

                assert!(addresses.add(there, source), "{source:?} {fate}");
                assert!(!addresses.is_claim(there));
                addresses.ban_peer(there.ip(), stranger);
                assert_eq!(addresses.next(9, at(0), is_unknown), [there]);
                addresses.connected(there, good);
                addresses.ban_peer(there.ip(), stranger);
                // Once is enough, and what was found there counts.
                assert!(!addresses.add(there, source));
                assert_eq!(addresses.count(), 1);
                addresses.ban_peer(there.ip(), good);
                assert!(!addresses.add(there, source));
                assert_eq!(addresses.count(), 0);
            }
        }

        // Nobody else names it: then it is as the peer says, until somebody
        // is found there.
        let mut addresses = claimed();
        addresses.released(there, at(0));
        assert!(!addresses.has_ready(at(0), is_unknown));
        assert_eq!(addresses.next(9, at(0), all), [there]);
        assert!(!addresses.is_claim(there));
        // It is dialled already.
        assert!(!addresses.add(there, PeerSource::Tracker));
        addresses.ban_peer(there.ip(), stranger);
        addresses.ended(there, at(0), false);
        assert!(addresses.has_ready(at(10), is_unknown));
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
        // The one that is left is of no use to a caller who says no to it.
        assert!(!addresses.has_ready(at(50), |_, known, _| known != Some(id)));
        assert!(addresses.has_ready(at(50), all));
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
    fn what_strangers_claim_comes_last_and_makes_room() {
        let mut addresses = Addresses::new(PAUSE);
        let share = PeerSource::Incoming.share() as u16;
        for port in 1..=share {
            assert!(addresses.add(address(port), PeerSource::Incoming));
        }
        assert!(!addresses.add(address(50_000), PeerSource::Incoming));
        // Also when they are banned, but those that are connected stay.
        addresses.connected(address(1), PeerId::new([1; 20]));
        for port in 2..=share {
            addresses.ban(address(port));
        }
        for port in 10_000..10_000 + MOST as u16 - share {
            assert!(addresses.add(address(port), PeerSource::Tracker));
        }
        assert_eq!(addresses.entries.len(), MOST);
        let better = [PeerSource::PeerExchange, PeerSource::Tracker];
        for (port, source) in (50_001..).zip(better) {
            assert!(addresses.add(address(port), source));
        }
        assert_eq!(addresses.entries.len(), MOST);
        assert_eq!(addresses.source(address(1)), Some(PeerSource::Incoming));

        // A tracker knows what a stranger has claimed before.
        let mut addresses = Addresses::new(PAUSE);
        for port in 1..=4 {
            addresses.add(address(port), PeerSource::Incoming);
        }
        assert!(!addresses.add(address(3), PeerSource::Tracker));
        assert!(!addresses.add(address(3), PeerSource::Dht));
        addresses.add(address(5), PeerSource::Dht);
        addresses.add(address(6), PeerSource::Caller);
        let next = addresses.next(4, at(0), all);
        assert_eq!(next, [3, 6, 5, 1].map(address));

        // However many there are, a few are dialled at a time.
        for port in 10..40 {
            addresses.add(address(port), PeerSource::Incoming);
        }
        assert_eq!(addresses.next(20, at(0), all).len(), MOST_CLAIMED - 1);
        assert!(addresses.next(20, at(0), all).is_empty());
        assert!(!addresses.has_ready(at(0), all));
        addresses.add(address(7), PeerSource::Tracker);
        assert!(addresses.has_ready(at(0), all));
        assert_eq!(addresses.next(20, at(0), all), [address(7)]);
        addresses.ended(address(1), at(0), false);
        assert_eq!(addresses.next(20, at(0), all).len(), 1);
    }

    #[test]
    fn no_origin_can_fill_the_list() {
        let origins = [
            PeerSource::Dht,
            PeerSource::PeerExchange,
            PeerSource::Incoming,
        ];
        let mut addresses = Addresses::new(PAUSE);
        for (number, source) in origins.into_iter().enumerate() {
            let ip = [10, 0, 1, number as u8];
            let lies = (1..=10_000).map(|port| SocketAddr::from((ip, port)));
            let taken = lies.filter(|lie| addresses.add(*lie, source)).count();
            assert_eq!(taken, source.share());
            assert_eq!(addresses.waiting(source), source.share());
        }
        assert!(addresses.count() < MOST / 2);
        // One that has failed makes room for another of the same origin.
        let lie = SocketAddr::from(([10, 0, 1, 0], 1));
        let new = SocketAddr::from(([10, 0, 1, 0], 20_000));
        addresses.ended(lie, at(0), false);
        assert!(addresses.add(new, PeerSource::Dht));
        assert!(!addresses.add(lie, PeerSource::Dht));
        for port in 1..=1_000 {
            assert!(addresses.add(address(port), PeerSource::Tracker));
        }

        // Nor does it get many attempts.
        for (source, attempts) in origins.into_iter().zip([3, 1, 10]) {
            let mut addresses = Addresses::new(PAUSE);
            addresses.add(address(1), source);
            for attempt in 1..=attempts {
                assert_eq!(addresses.count(), 1, "{source:?} {attempt}");
                addresses.ended(address(1), at(0), false);
            }
            assert_eq!(addresses.count(), 0, "{source:?}");
        }
    }

    #[test]
    fn what_a_liar_has_named_is_forgotten() {
        let [liar, honest] = [1, 2].map(|last| IpAddr::from([10, 0, 9, last]));
        let mut addresses = Addresses::new(PAUSE);
        for port in 1..=5 {
            assert!(addresses.add(address(port), PeerSource::PeerExchange));
            addresses.set_witness(address(port), if port == 5 { honest } else { liar });
        }
        assert_eq!(addresses.next(2, at(0), all), [address(1), address(2)]);
        assert_eq!(addresses.take_witness(address(1)), Some(liar));
        assert_eq!(addresses.take_witness(address(1)), None);
        // A tracker knows it as well.
        addresses.add(address(3), PeerSource::Tracker);
        addresses.disown(liar);
        // The second is being dialled.
        assert_eq!(addresses.count(), 4);
        assert_eq!(addresses.source(address(4)), None);
        // Whoever dials it later still knows whom to blame.
        addresses.release_dialled(at(0));
        assert_eq!(addresses.take_witness(address(2)), Some(liar));
    }

    #[test]
    fn whoever_was_there_before_is_dialled_first() {
        let mut addresses = with([1, 2, 3]);
        addresses.connected(address(3), PeerId::new([3; 20]));
        addresses.released(address(3), at(7));
        assert_eq!(addresses.next(2, at(8), all), [address(3), address(1)]);
    }

    #[test]
    fn strangers_do_not_push_out_what_others_have_named() {
        let mut addresses = with(1..=MOST as u16);
        addresses.ended(address(7), at(0), false);
        assert!(!addresses.add(address(50_000), PeerSource::Incoming));
        assert!(!addresses.add(address(50_000), PeerSource::PeerExchange));
        assert!(addresses.add(address(50_000), PeerSource::Caller));
        assert_eq!(addresses.source(address(7)), None);
    }
}
