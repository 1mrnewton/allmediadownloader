//! Peer exchange: the messages, what we tell others, and what we believe.

mod common;

use std::collections::{BTreeMap, BTreeSet};
use std::net::{IpAddr, SocketAddr};
use std::time::Duration;

use allmedia_torrent::Info;
use allmedia_torrent::bencode::Item;
use allmedia_torrent::peer::ExtensionError;
use allmedia_torrent::pex::{
    INTERVAL, Inbox, Outbox, PexFlags, PexMessage, PexPeer, Received, is_allowed,
};
use common::Random;

const NOW: Duration = Duration::ZERO;

fn at(seconds: u64) -> Duration {
    Duration::from_secs(seconds)
}

/// The public address with this number.
fn public(number: usize) -> SocketAddr {
    let ip = 0x5000_0000 + number as u32;
    SocketAddr::new(IpAddr::from(ip.to_be_bytes()), 6881)
}

fn v6(number: usize) -> SocketAddr {
    let ip = [0x2001, 0xdb8, 0, 0, 0, 0, 0, number as u16 + 1];
    SocketAddr::new(IpAddr::from(ip), 51413)
}

fn peer(address: SocketAddr) -> PexPeer {
    let flags = PexFlags::NONE;
    PexPeer { address, flags }
}

fn added(addresses: impl IntoIterator<Item = SocketAddr>) -> PexMessage {
    PexMessage {
        added: addresses.into_iter().map(peer).collect(),
        dropped: Vec::new(),
    }
}

fn addresses(message: &PexMessage) -> Vec<SocketAddr> {
    message.added.iter().map(|peer| peer.address).collect()
}

#[test]
fn a_message_has_the_keys_of_the_document() {
    let message = PexMessage {
        added: vec![
            PexPeer {
                address: "1.2.3.4:6881".parse().unwrap(),
                flags: PexFlags::SEED | PexFlags::REACHABLE,
            },
            PexPeer {
                address: "[2001:db8::1]:258".parse().unwrap(),
                flags: PexFlags::UTP,
            },
        ],
        dropped: vec![
            "5.6.7.8:1".parse().unwrap(),
            "[2001:db8::2]:2".parse().unwrap(),
        ],
    };
    let bytes = message.to_bytes();
    let expected = [
        &b"d5:added6:\x01\x02\x03\x04\x1a\xe17:added.f1:\x12"[..],
        b"6:added618:\x20\x01\x0d\xb8\0\0\0\0\0\0\0\0\0\0\0\x01\x01\x028:added6.f1:\x04",
        b"7:dropped6:\x05\x06\x07\x08\0\x01",
        b"8:dropped618:\x20\x01\x0d\xb8\0\0\0\0\0\0\0\0\0\0\0\x02\0\x02e",
    ]
    .concat();
    assert_eq!(
        bytes,
        expected,
        "{} is not {}",
        bytes.escape_ascii(),
        expected.escape_ascii()
    );
    assert_eq!(PexMessage::from_bytes(&bytes), Ok(message));
    // One of the lists is always there.
    assert_eq!(PexMessage::default().to_bytes(), b"d5:added0:e");
}

#[test]
fn messages_are_read_back_as_written() {
    let mut random = Random::new(1);
    for _ in 0..2_000 {
        let mut list = |most: usize| -> Vec<SocketAddr> {
            let four = random.below(most + 1);
            let six = random.below(most + 1 - four);
            let four = (0..four)
                .map(|_| public(random.below(1 << 20)))
                .collect::<Vec<_>>();
            four.into_iter().chain((0..six).map(v6)).collect()
        };
        let (new, dropped) = (list(50), list(50));
        let new = new.into_iter().map(|address| PexPeer {
            address,
            flags: PexFlags::from_bits(random.byte()),
        });
        let message = PexMessage {
            added: new.collect(),
            dropped,
        };
        assert_eq!(PexMessage::from_bytes(&message.to_bytes()), Ok(message));
    }
}

#[test]
fn a_message_has_fifty_of_each_at_most() {
    let many: Vec<SocketAddr> = (0..40).map(public).chain((0..40).map(v6)).collect();
    let message = PexMessage {
        dropped: many.clone(),
        ..added(many.clone())
    };
    let read = PexMessage::from_bytes(&message.to_bytes()).unwrap();
    assert_eq!(addresses(&read), many[..50]);
    assert_eq!(read.dropped, many[..50]);

    // Others may send more in their first message. It is read as far as that.
    let list = [1, 2, 3, 4, 5, 6].repeat(300);
    let payload = Item::dict([
        ("added", Item::from(list.clone())),
        ("added.f", Item::from(vec![2; 300])),
        ("dropped", Item::from(list)),
    ])
    .encode();
    let read = PexMessage::from_bytes(&payload).unwrap();
    assert_eq!((read.added.len(), read.dropped.len()), (50, 50));

    let long = vec![b'l'; PexMessage::MAX_LEN + 1];
    assert!(matches!(
        PexMessage::from_bytes(&long),
        Err(ExtensionError::TooLong { .. })
    ));
}

#[test]
fn wrong_lengths_are_errors_and_other_keys_are_not() {
    let read =
        |entries: Vec<(&'static str, Item)>| PexMessage::from_bytes(&Item::dict(entries).encode());
    let bytes = |length: usize| Item::from(vec![1; length]);
    for (key, length) in [
        ("added", 5),
        ("added", 7),
        ("dropped", 1),
        ("added6", 6),
        ("dropped6", 19),
    ] {
        assert_eq!(
            read(vec![(key, bytes(length))]),
            Err(ExtensionError::Key(key))
        );
        assert_eq!(
            read(vec![(key, Item::from(1))]),
            Err(ExtensionError::Key(key))
        );
    }
    for (list, flags, entry) in [("added", "added.f", 6), ("added6", "added6.f", 18)] {
        for length in [0, 1, 3] {
            let result = read(vec![(list, bytes(2 * entry)), (flags, bytes(length))]);
            assert_eq!(result, Err(ExtensionError::Key(flags)));
        }
        assert_eq!(
            read(vec![(flags, bytes(1))]),
            Err(ExtensionError::Key(flags))
        );
        // Without flags nothing is known.
        let message = read(vec![(list, bytes(2 * entry))]).unwrap();
        assert!(
            message
                .added
                .iter()
                .all(|peer| peer.flags == PexFlags::NONE)
        );
        assert_eq!(message.added.len(), 2);
    }
    let extra = read(vec![
        ("added", bytes(6)),
        ("added7", bytes(5)),
        ("zz", Item::list([Item::from(1)])),
    ]);
    assert_eq!(extra.unwrap().added.len(), 1);
    assert_eq!(read(vec![]), Ok(PexMessage::default()));
    // Whatever it is, also what we could not read.
    for value in [
        "i9e",
        "i99999999999999999999e",
        "i-0e",
        "ld1:bi007eee",
        "0:",
    ] {
        for payload in [
            format!("d5:added6:\x01\x02\x03\x04\x1a\x011:x{value}e"),
            format!("d1:a{value}5:added6:\x01\x02\x03\x04\x1a\x01e"),
        ] {
            let message = PexMessage::from_bytes(payload.as_bytes()).unwrap();
            assert_eq!(addresses(&message), ["1.2.3.4:6657".parse().unwrap()]);
        }
    }
    let number = b"d5:addedi99999999999999999999ee";
    assert_eq!(
        PexMessage::from_bytes(number),
        Err(ExtensionError::Key("added"))
    );
    for payload in [&b""[..], b"le", b"i1e", b"d5:added"] {
        assert_eq!(
            PexMessage::from_bytes(payload),
            Err(ExtensionError::NotADictionary)
        );
    }
}

#[test]
fn only_a_torrent_that_is_not_private_has_peer_exchange() {
    for (private, allowed) in [(None, true), (Some(0), true), (Some(1), false)] {
        let mut entries = vec![
            ("length", Item::from(1)),
            ("name", Item::from("a")),
            ("piece length", Item::from(16_384)),
            ("pieces", Item::from(vec![0; 20])),
        ];
        entries.extend(private.map(|value| ("private", Item::from(value))));
        let info = Info::from_bytes(&Item::dict(entries).encode()).unwrap();
        assert_eq!(is_allowed(&info), allowed, "{private:?}");
    }
}

/// Peers 0 to `count`, all connected and none listening.
fn outbox(count: usize) -> Outbox<usize> {
    let mut outbox = Outbox::new();
    for number in 0..count {
        let address = public(number);
        outbox.connected(number, address.ip(), Some(address.port()), PexFlags::NONE);
    }
    outbox
}

#[test]
fn a_peer_hears_what_changed_and_once_a_minute() {
    let mut outbox = outbox(3);
    assert_eq!(outbox.next(NOW), None, "nobody wants to know");
    assert_eq!(outbox.deadline(), None);
    outbox.speaks(0, true);
    let first = outbox.next(NOW);
    assert_eq!(first, Some((0, added([public(1), public(2)]))));
    assert_eq!(outbox.next(at(600)), None, "there is no news");
    assert_eq!(outbox.deadline(), None);

    // One leaves and one comes, soon after a message.
    let mut outbox = self::outbox(3);
    outbox.speaks(0, true);
    outbox.next(NOW);
    outbox.disconnected(1);
    outbox.connected(3, public(3).ip(), Some(6881), PexFlags::SEED);
    assert_eq!(outbox.next(at(59)), None);
    assert_eq!(outbox.deadline(), Some(INTERVAL));
    let (_, message) = outbox.next(at(60)).unwrap();
    assert_eq!(addresses(&message), [public(3)]);
    assert_eq!(message.added[0].flags, PexFlags::SEED);
    assert_eq!(message.dropped, [public(1)]);

    // Who comes back before the next message was never gone.
    outbox.disconnected(3);
    outbox.connected(4, public(3).ip(), Some(6881), PexFlags::NONE);
    assert_eq!(outbox.next(at(120)), None);
    // And one that came and went is not worth a word.
    outbox.connected(5, public(5).ip(), Some(6881), PexFlags::NONE);
    outbox.disconnected(5);
    assert_eq!(outbox.next(at(180)), None);
    // Nothing goes to those that have turned it off.
    outbox.disconnected(4);
    outbox.speaks(0, false);
    assert_eq!(outbox.next(at(240)), None);
}

#[test]
fn what_does_not_fit_waits_for_the_next_message() {
    let mut outbox = outbox(121);
    outbox.speaks(0, true);
    let mut told = BTreeSet::new();
    for (minute, count) in [50, 50, 20].into_iter().enumerate() {
        let now = INTERVAL * minute as u32;
        let (_, message) = outbox.next(now).unwrap();
        assert_eq!(message.added.len(), count);
        told.extend(addresses(&message));
        assert_eq!(outbox.next(now), None);
    }
    assert_eq!(told, (1..121).map(public).collect());
    for number in 1..121 {
        outbox.disconnected(number);
    }
    for (minute, count) in [50, 50, 20].into_iter().enumerate() {
        let (_, message) = outbox.next(INTERVAL * (3 + minute as u32)).unwrap();
        assert_eq!((message.added.len(), message.dropped.len()), (0, count));
    }
    assert_eq!(outbox.next(at(3600)), None);
}

#[test]
fn nobody_hears_of_itself_or_of_what_is_not_known() {
    let mut outbox = outbox(2);
    // Connected to us, so the port is not known yet.
    outbox.connected(2, public(2).ip(), None, PexFlags::NONE);
    outbox.connected(3, public(3).ip(), Some(0), PexFlags::NONE);
    // A second program at the address of peer 2.
    let beside = SocketAddr::new(public(2).ip(), 7000);
    outbox.connected(4, beside.ip(), Some(beside.port()), PexFlags::NONE);
    for number in 0..5 {
        outbox.speaks(number, true);
    }
    let mut all: BTreeMap<usize, Vec<SocketAddr>> = BTreeMap::new();
    while let Some((peer, message)) = outbox.next(NOW) {
        all.insert(peer, addresses(&message));
    }
    assert_eq!(all[&0], [public(1), beside]);
    assert_eq!(all[&2], [public(0), public(1)], "that might be itself");
    assert_eq!(all[&4], [public(0), public(1)]);
    // Its handshake says where it listens.
    outbox.connected(2, public(2).ip(), Some(6881), PexFlags::NONE);
    let (peer, message) = outbox.next(INTERVAL).unwrap();
    assert_eq!((peer, addresses(&message)), (0, vec![public(2)]));
    let two = std::iter::from_fn(|| outbox.next(INTERVAL)).find(|(peer, _)| *peer == 2);
    assert_eq!(
        two.map(|(_, message)| addresses(&message)),
        Some(vec![beside])
    );
}

#[test]
fn private_addresses_stay_in_their_network() {
    let mut outbox = Outbox::new();
    for (number, ip) in ["192.168.0.2", "192.168.0.3", "10.0.0.4", "80.0.0.5"]
        .iter()
        .enumerate()
    {
        outbox.connected(number, ip.parse().unwrap(), Some(1000), PexFlags::NONE);
        outbox.speaks(number, true);
    }
    let mut told = BTreeMap::new();
    while let Some((peer, message)) = outbox.next(NOW) {
        let ips = message
            .added
            .iter()
            .map(|peer| peer.address.ip().to_string());
        told.insert(peer, ips.collect::<Vec<_>>());
    }
    assert_eq!(
        told,
        [
            (0, vec!["80.0.0.5".to_owned(), "192.168.0.3".to_owned()]),
            (1, vec!["80.0.0.5".to_owned(), "192.168.0.2".to_owned()]),
            (2, vec!["80.0.0.5".to_owned()]),
        ]
        .into()
    );
}

/// Whatever happens, what a peer knows from the messages is what is true, but
/// for what is still to be told, and all limits hold.
#[test]
fn the_messages_add_up_to_the_connections() {
    for seed in 0..50 {
        let mut random = Random::new(seed);
        let mut outbox = Outbox::new();
        let mut connected: BTreeMap<usize, SocketAddr> = BTreeMap::new();
        let mut ever = BTreeSet::new();
        let mut known: BTreeMap<usize, BTreeSet<SocketAddr>> = BTreeMap::new();
        let mut last: BTreeMap<usize, Duration> = BTreeMap::new();
        let mut now = NOW;
        for connection in 0..400 {
            now += Duration::from_millis(random.below(4_000) as u64);
            if random.one_in(3) {
                if let Some(gone) = connected.keys().nth(random.below(connected.len() + 1)) {
                    let gone = *gone;
                    outbox.disconnected(gone);
                    connected.remove(&gone);
                    known.remove(&gone);
                }
            } else {
                let address = public(random.below(150));
                outbox.connected(connection, address.ip(), Some(6881), PexFlags::NONE);
                outbox.speaks(connection, true);
                connected.insert(connection, address);
                ever.insert(address);
            }
            // At the end there is time for everything.
            let rounds = if connection == 399 { 10 } else { 1 };
            for _ in 0..rounds {
                while let Some((peer, message)) = outbox.next(now) {
                    let before = last.insert(peer, now);
                    assert!(before.is_none_or(|before| now - before >= INTERVAL));
                    assert!(!message.is_empty());
                    assert!(message.added.len() <= 50 && message.dropped.len() <= 50);
                    let known = known.entry(peer).or_default();
                    for address in addresses(&message) {
                        assert!(ever.contains(&address) && address != connected[&peer]);
                        assert!(!message.dropped.contains(&address));
                        assert!(known.insert(address), "told twice");
                    }
                    for address in &message.dropped {
                        assert!(known.remove(address), "was never told");
                    }
                }
                now += Duration::from_secs(60 * (rounds - 1));
            }
        }
        assert_eq!(outbox.deadline(), None);
        for (peer, own) in &connected {
            let mut others: BTreeSet<SocketAddr> = connected.values().copied().collect();
            others.remove(own);
            assert_eq!(known.get(peer).cloned().unwrap_or_default(), others);
        }
    }
}

fn ip() -> IpAddr {
    public(1 << 24).ip()
}

#[test]
fn one_message_a_minute_is_read() {
    let mut inbox = Inbox::new();
    let mut number = 0;
    let mut send = |inbox: &mut Inbox<u8>, peer, seconds| {
        number += 1;
        inbox.received(peer, ip(), &added([public(number)]), at(seconds))
    };
    let taken = Received::Taken(1);
    assert_eq!(send(&mut inbox, 1, 0), taken);
    assert_eq!(send(&mut inbox, 1, 0), Received::TooSoon);
    assert_eq!(send(&mut inbox, 1, 49), Received::TooSoon);
    assert_eq!(
        send(&mut inbox, 2, 49),
        taken,
        "each peer has its own minute"
    );
    // A little early is fine, but it does not add up.
    assert_eq!(send(&mut inbox, 1, 50), taken);
    assert_eq!(send(&mut inbox, 1, 109), Received::TooSoon);
    assert_eq!(send(&mut inbox, 1, 110), taken);
    assert_eq!(send(&mut inbox, 1, 169), Received::TooSoon);
    assert_eq!(inbox.len(), 4);
    let mut read = 0;
    for second in 1000..1000 + 3600 {
        read += usize::from(send(&mut inbox, 3, second) == taken);
    }
    assert!((60..=61).contains(&read), "{read}");
}

#[test]
fn what_is_of_no_use_is_not_taken() {
    let mut inbox = Inbox::new();
    let mut take = |peer: u8, from: &str, list: &[&str]| {
        let list = list.iter().map(|address| address.parse().unwrap());
        inbox.received(peer, from.parse().unwrap(), &added(list), NOW)
    };
    let useless = [
        "80.0.0.1:0",
        "0.0.0.0:80",
        "224.0.0.1:80",
        "255.255.255.255:80",
        "[::]:80",
        "[ff02::1]:80",
        "[fe80::1]:80",
        "[::7f00:1]:80",
        "[64:ff9b::a00:1]:80",
        "[2002:a00:1::]:80",
        "[fec0::1]:80",
    ];
    let private = [
        "192.168.1.1:80",
        "10.0.0.1:80",
        "127.0.0.1:80",
        "[fd00::1]:80",
    ];
    assert_eq!(take(1, "80.0.0.9", &useless), Received::Taken(0));
    assert_eq!(take(2, "80.0.0.9", &private), Received::Taken(0));
    assert_eq!(take(3, "192.168.7.7", &private), Received::Taken(1));
    // Several ports of one public address, and of one private one.
    let ports = [
        "80.0.0.1:1",
        "80.0.0.1:2",
        "[::ffff:80.0.0.1]:3",
        "80.0.0.1:1",
    ];
    assert_eq!(take(4, "80.0.0.9", &ports), Received::Taken(1));
    let ports = ["127.0.0.1:1", "127.0.0.1:2", "127.0.0.1:1"];
    assert_eq!(take(5, "127.0.0.1", &ports), Received::Taken(2));
    // What is new and gone at once.
    let message = PexMessage {
        dropped: vec![public(1)],
        ..added([public(1), public(2)])
    };
    assert_eq!(inbox.received(6, ip(), &message, NOW), Received::Taken(1));
}

#[test]
fn sources_take_turns_and_an_address_comes_once() {
    let mut inbox = Inbox::new();
    inbox.received('a', ip(), &added((0..40).map(public)), NOW);
    inbox.received('b', ip(), &added([public(0), public(100)]), NOW);
    inbox.received('c', ip(), &added([public(200)]), NOW);
    // They may leave, and what they said stays.
    inbox.left('c');
    let next = std::iter::from_fn(|| inbox.candidate());
    let next: Vec<_> = next.map(|next| (next.source, next.address)).collect();
    let first = [
        ('a', public(0)),
        ('b', public(100)),
        ('c', public(200)),
        ('a', public(1)),
        ('a', public(2)),
    ];
    assert_eq!(next[..5], first);
    assert_eq!(next.len(), 42);
    // It is not new when somebody else says it.
    let again = inbox.received('d', ip(), &added([public(7), public(300)]), NOW);
    assert_eq!(again, Received::Taken(1));
    assert_eq!(
        inbox.candidate().map(|next| next.address),
        Some(public(300))
    );
    assert_eq!(inbox.candidate(), None);
}

#[test]
fn a_source_that_is_ignored_takes_its_addresses_with_it() {
    let mut inbox = Inbox::new();
    inbox.received('a', ip(), &added([public(1), public(2)]), NOW);
    inbox.received('b', ip(), &added([public(2), public(3)]), NOW);
    inbox.ignore('a');
    assert_eq!(
        inbox.received('a', ip(), &added([public(4)]), at(600)),
        Received::Ignored
    );
    let next = std::iter::from_fn(|| inbox.candidate());
    let next: Vec<_> = next.map(|next| (next.source, next.address)).collect();
    assert_eq!(next, [('b', public(2)), ('b', public(3))]);
}

#[test]
fn a_source_and_all_of_them_have_a_limit() {
    let most = Inbox::<usize>::MAX_PER_SOURCE;
    let mut inbox = Inbox::new();
    let batch = |from: usize| added((from..from + 50).map(public));
    let mut taken = 0;
    for round in 0..10 {
        let message = batch(round * 50);
        if let Received::Taken(count) = inbox.received(0, ip(), &message, at(round as u64 * 60)) {
            taken += count;
        }
    }
    assert_eq!((taken, inbox.len()), (most, most));
    // What was tried makes room for what is new.
    for _ in 0..30 {
        assert!(inbox.candidate().is_some());
    }
    let result = inbox.received(0, ip(), &batch(5_000), at(6_000));
    assert_eq!((result, inbox.len()), (Received::Taken(30), most));

    // Many liars, that also leave and come back, fill everything there is.
    let all = Inbox::<usize>::MAX_ADDRESSES;
    for source in 1..200 {
        for round in 0..4 {
            let message = batch(10_000 + source * 200 + round * 50);
            inbox.received(source, ip(), &message, at(round as u64 * 60));
            assert!(inbox.len() <= all);
        }
        inbox.left(source);
    }
    assert_eq!(inbox.len(), all);
    // An honest one is heard all the same, until it has as many as the rest:
    // 2000 for 200 sources.
    let honest: Vec<_> = (0..10).map(|number| public(900_000 + number)).collect();
    let result = inbox.received(1000, ip(), &added(honest.clone()), NOW);
    assert_eq!((result, inbox.len()), (Received::Taken(9), all));
}

/// A long session: peers come, tell us something, are tried and leave.
#[test]
fn what_was_tried_never_keeps_out_what_is_new() {
    let all = Inbox::<usize>::MAX_ADDRESSES;
    for (sources, each) in [(5_000, 1), (3_000, 10), (400, 50)] {
        let mut inbox = Inbox::new();
        for source in 0..sources {
            let now = at(source as u64 * 20);
            let first = source * each;
            let message = added((first..first + each).map(public));
            let result = inbox.received(source, ip(), &message, now);
            assert_eq!(result, Received::Taken(each), "source {source}");
            let next = std::iter::from_fn(|| inbox.candidate());
            let next: Vec<_> = next.map(|next| next.address).collect();
            assert_eq!(next, addresses(&message), "source {source}");
            assert_eq!(inbox.len(), all.min(first + each));
            if source >= 30 {
                inbox.left(source - 30);
            }
        }
        // The last ones are still known, and the first are forgotten.
        let last = sources * each - 1;
        let message = added([public(last), public(0)]);
        let result = inbox.received(9_999, ip(), &message, NOW);
        assert_eq!(result, Received::Taken(1));
        assert_eq!(inbox.candidate().map(|next| next.address), Some(public(0)));
    }
}

/// With no room left, first goes what was tried of those that have left, then
/// what was tried of the others, and only then what nobody has tried.
#[test]
fn what_was_tried_goes_before_what_was_not() {
    let all = Inbox::<usize>::MAX_ADDRESSES;
    let mut inbox = Inbox::new();
    // Two with one address each that is tried, of which the later one leaves.
    for source in [1, 2] {
        inbox.received(source, ip(), &added([public(source)]), NOW);
        assert_eq!(inbox.candidate().map(|next| next.source), Some(source));
    }
    inbox.left(2);
    // Others fill the rest, and nobody tries what they say.
    let rest: Vec<_> = (0..all - 2).map(|number| public(1_000 + number)).collect();
    for (number, some) in rest.chunks(50).enumerate() {
        let message = added(some.iter().copied());
        inbox.received(10 + number, ip(), &message, NOW);
    }
    assert_eq!(inbox.len(), all);
    let tried = |inbox: &Inbox<usize>, number| {
        let message = added([public(number)]);
        inbox.clone().received(999, ip(), &message, NOW) == Received::Taken(0)
    };
    let untried = |inbox: &Inbox<usize>| {
        let mut inbox = inbox.clone();
        std::iter::from_fn(|| inbox.candidate()).count()
    };
    assert!(tried(&inbox, 1) && tried(&inbox, 2));
    for (source, left, count) in [(100, true, all - 1), (101, false, all), (102, false, all)] {
        let message = added([public(10_000 + source)]);
        let result = inbox.received(source, ip(), &message, NOW);
        assert_eq!(result, Received::Taken(1));
        assert_eq!((tried(&inbox, 1), tried(&inbox, 2)), (left, false));
        assert_eq!((untried(&inbox), inbox.len()), (count, all));
    }
}

#[test]
fn random_bytes_never_panic() {
    let mut random = Random::new(0xfe);
    let full = PexMessage {
        dropped: (50..70).map(public).chain((0..5).map(v6)).collect(),
        ..added((0..20).map(public).chain((10..20).map(v6)))
    }
    .to_bytes();
    let mut inbox = Inbox::new();
    let (mut read, mut now) = (0, NOW);
    for _ in 0..50_000 {
        let mut payload = if random.one_in(5) {
            (0..random.below(60)).map(|_| random.byte()).collect()
        } else {
            full.clone()
        };
        for _ in 0..random.below(4) {
            let place = random.below(payload.len() + 1);
            match random.below(4) {
                0 => payload.truncate(place),
                1 => payload.insert(place, random.byte()),
                2 if place < payload.len() => payload[place] = random.byte(),
                _ => {
                    let end = (place + random.below(40)).min(payload.len());
                    let stretch = payload[place..end].to_vec();
                    payload.splice(place..place, stretch);
                }
            }
        }
        let Ok(message) = PexMessage::from_bytes(&payload) else {
            continue;
        };
        read += 1;
        assert!(message.added.len() <= 50 && message.dropped.len() <= 50);
        let again = PexMessage::from_bytes(&message.to_bytes()).unwrap();
        assert_eq!(again.added.len(), message.added.len());
        assert_eq!(again.dropped.len(), message.dropped.len());

        now += Duration::from_millis(random.below(20_000) as u64);
        let source = random.below(100);
        inbox.received(source, public(random.below(9)).ip(), &message, now);
        match random.below(20) {
            0 => inbox.left(source),
            1 => inbox.ignore(source),
            _ => {}
        }
        if let Some(next) = inbox.candidate() {
            assert!(next.address.port() != 0 && !next.address.ip().is_multicast());
        }
        assert!(inbox.len() <= Inbox::<usize>::MAX_ADDRESSES);
    }
    assert!(read > 10_000, "{read}");
}
