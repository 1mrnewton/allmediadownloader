//! The DHT without sockets: the examples of BEP 5, single nodes, hostile
//! packets, and a network of hundreds of nodes in memory with made-up time.

// Helpers, not only tests, may panic when something cannot be set up.
#![allow(clippy::unwrap_used)]

mod common;

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, BinaryHeap, VecDeque};
use std::net::{Ipv4Addr, SocketAddrV4};
use std::num::NonZeroU16;
use std::time::Duration;

use allmedia_torrent::InfoHash;
use allmedia_torrent::bencode::Item;
use allmedia_torrent::dht::krpc::{
    Body, CompactNodes, Message, Query, Question, Refusal, Reply, Unreadable,
};
use allmedia_torrent::dht::{
    AddressRules, Contact, Event, LookupId, MAX_LOOKUPS, MAX_PACKET, MAX_PEERS_PER_TORRENT,
    MAX_QUERIES, MAX_REPLIES_PER_ADDRESS, MAX_STORED_PEERS, Node, NodeId, NodeOptions, PEER_LIFE,
    QUERY_TIMEOUT, Report, Saved,
};
use common::Random;

const START: Duration = Duration::ZERO;
const SECOND: Duration = Duration::from_secs(1);
const MINUTE: Duration = Duration::from_secs(60);

const TORRENT: InfoHash = InfoHash::new(*b"mnopqrstuvwxyz123456");

/// The id most of the examples of BEP 5 use.
const ALICE: NodeId = NodeId::new(*b"abcdefghij0123456789");

fn at(address: &str) -> SocketAddrV4 {
    address.parse().unwrap()
}

fn port(port: u16) -> NonZeroU16 {
    port.try_into().unwrap()
}

/// A node that draws its random numbers from `seed`.
fn node(seed: u64, options: NodeOptions, now: Duration) -> Node {
    let mut random = Random::new(seed);
    let fill = move |bytes: &mut [u8]| bytes.fill_with(|| random.byte());
    Node::new(options, fill, now).unwrap()
}

fn quiet_node(seed: u64) -> Node {
    node(seed, NodeOptions::default(), START)
}

fn sent(node: &mut Node) -> Vec<(SocketAddrV4, Message)> {
    std::iter::from_fn(|| node.poll_send())
        .map(|(to, packet)| (to, Message::read(&packet).unwrap()))
        .collect()
}

fn query(id: NodeId, question: Question) -> Vec<u8> {
    message(b"aa", Body::Query(Query { id, question }))
}

fn message(transaction: &[u8], body: Body) -> Vec<u8> {
    let transaction = transaction.to_vec();
    Message {
        transaction,
        version: None,
        body,
    }
    .to_bytes()
}

/// Sends a query and gives the answer, if there is one.
fn exchange(
    node: &mut Node,
    from: SocketAddrV4,
    question: Question,
    now: Duration,
) -> Option<Body> {
    node.handle(from, &query(ALICE, question), now);
    sent(node)
        .into_iter()
        .find(|(to, message)| *to == from && message.transaction == b"aa")
        .map(|(_, message)| message.body)
}

fn token(node: &mut Node, from: SocketAddrV4, now: Duration) -> Vec<u8> {
    let question = Question::GetPeers { info_hash: TORRENT };
    match exchange(node, from, question, now) {
        Some(Body::Reply(reply)) => reply.token.unwrap(),
        other => panic!("{other:?}"),
    }
}

fn announce(port: u16, token: &[u8]) -> Question {
    Question::AnnouncePeer {
        info_hash: TORRENT,
        port,
        implied_port: false,
        token: token.to_vec(),
    }
}

fn is_accepted(body: Option<Body>) -> bool {
    match body {
        Some(Body::Reply(_)) => true,
        Some(Body::Error(refusal)) => {
            assert_eq!(refusal.code, Refusal::PROTOCOL);
            false
        }
        other => panic!("{other:?}"),
    }
}

// The examples of BEP 5

/// Reads the packet, compares it, and writes it again.
fn example(packet: &[u8], body: Body) {
    let expected = Message {
        transaction: b"aa".to_vec(),
        version: None,
        body,
    };
    assert_eq!(Message::read(packet).unwrap(), expected);
    let written = expected.to_bytes();
    assert_eq!(
        written.escape_ascii().to_string(),
        packet.escape_ascii().to_string()
    );
}

fn asked(question: Question) -> Body {
    Body::Query(Query {
        id: ALICE,
        question,
    })
}

#[test]
fn bep5_error() {
    example(
        b"d1:eli201e23:A Generic Error Ocurrede1:t2:aa1:y1:ee",
        Body::Error(Refusal {
            code: Refusal::GENERIC,
            text: "A Generic Error Ocurred".to_owned(),
        }),
    );
}

#[test]
fn bep5_ping() {
    example(
        b"d1:ad2:id20:abcdefghij0123456789e1:q4:ping1:t2:aa1:y1:qe",
        asked(Question::Ping),
    );
    example(
        b"d1:rd2:id20:mnopqrstuvwxyz123456e1:t2:aa1:y1:re",
        Body::Reply(Reply::new(TORRENT.into())),
    );
}

/// The nine bytes the examples have in place of nodes: "def456...".
fn nodes_of_the_example(message: &[u8]) -> CompactNodes {
    let Body::Reply(reply) = Message::read(message).unwrap().body else {
        panic!("not a reply");
    };
    let nodes = reply.nodes.unwrap();
    assert_eq!(nodes.as_bytes(), b"def456...");
    assert_eq!(nodes.iter().count(), 0);
    nodes
}

#[test]
fn bep5_find_node() {
    example(
        b"d1:ad2:id20:abcdefghij01234567896:target20:mnopqrstuvwxyz123456e1:q9:find_node1:t2:aa1:y1:qe",
        asked(Question::FindNode {
            target: TORRENT.into(),
        }),
    );
    let reply = b"d1:rd2:id20:0123456789abcdefghij5:nodes9:def456...e1:t2:aa1:y1:re";
    example(
        reply,
        Body::Reply(Reply {
            nodes: Some(nodes_of_the_example(reply)),
            ..Reply::new(NodeId::new(*b"0123456789abcdefghij"))
        }),
    );
}

#[test]
fn bep5_get_peers() {
    example(
        b"d1:ad2:id20:abcdefghij01234567899:info_hash20:mnopqrstuvwxyz123456e1:q9:get_peers1:t2:aa1:y1:qe",
        asked(Question::GetPeers { info_hash: TORRENT }),
    );
    example(
        b"d1:rd2:id20:abcdefghij01234567895:token8:aoeusnth6:valuesl6:axje.u6:idhtnmee1:t2:aa1:y1:re",
        Body::Reply(Reply {
            token: Some(b"aoeusnth".to_vec()),
            values: Some(vec![
                SocketAddrV4::new(Ipv4Addr::from(*b"axje"), u16::from_be_bytes(*b".u")),
                SocketAddrV4::new(Ipv4Addr::from(*b"idht"), u16::from_be_bytes(*b"nm")),
            ]),
            ..Reply::new(ALICE)
        }),
    );
    let reply =
        b"d1:rd2:id20:abcdefghij01234567895:nodes9:def456...5:token8:aoeusnthe1:t2:aa1:y1:re";
    example(
        reply,
        Body::Reply(Reply {
            nodes: Some(nodes_of_the_example(reply)),
            token: Some(b"aoeusnth".to_vec()),
            ..Reply::new(ALICE)
        }),
    );
}

#[test]
fn bep5_announce_peer() {
    example(
        b"d1:ad2:id20:abcdefghij012345678912:implied_porti1e9:info_hash20:mnopqrstuvwxyz1234564:porti6881e5:token8:aoeusnthe1:q13:announce_peer1:t2:aa1:y1:qe",
        asked(Question::AnnouncePeer {
            info_hash: TORRENT,
            port: 6881,
            implied_port: true,
            token: b"aoeusnth".to_vec(),
        }),
    );
}

// Messages

#[test]
fn unknown_keys_and_ipv6_peers_are_passed_over() {
    let packet = b"d2:ip6:abcdef1:rd2:id20:abcdefghij01234567896:nodes638:\
        aaaaaaaaaaaaaaaaaaaabbbbbbbbbbbbbbbbcc1:pi7e6:valuesl6:axje.u18:\
        aaaaaaaaaaaaaaaaaai3eee1:t2:aa1:v4:LT\x01\x021:y1:re";
    let message = Message::read(packet).unwrap();
    assert_eq!(message.version.as_deref(), Some(&b"LT\x01\x02"[..]));
    let Body::Reply(reply) = message.body else {
        panic!("not a reply");
    };
    assert_eq!(reply.values.unwrap(), [at("97.120.106.101:11893")]);
    assert_eq!(reply.nodes, None);
}

#[test]
fn a_bad_query_is_told_what_is_wrong_with_it() {
    let code = |arguments: &str, method: &str| {
        let packet = format!("d1:a{arguments}1:q{}:{method}1:t1:x1:y1:qe", method.len());
        match Message::read(packet.as_bytes()) {
            Err(Unreadable::Query {
                transaction,
                refusal,
            }) => {
                assert_eq!(transaction, b"x");
                refusal.code
            }
            other => panic!("{packet}: {other:?}"),
        }
    };
    let id = "2:id20:abcdefghij0123456789";
    let hash = "9:info_hash20:abcdefghij0123456789";
    for (arguments, method) in [
        ("de".to_owned(), "ping"),
        ("le".to_owned(), "ping"),
        ("d2:id19:abcdefghij012345678e".to_owned(), "ping"),
        ("d2:idi5ee".to_owned(), "ping"),
        (format!("d{id}e"), "find_node"),
        (format!("d{id}9:info_hash3:abce"), "get_peers"),
        // No port, a port that is none, no token, a token far too long.
        (format!("d{id}{hash}5:token1:xe"), "announce_peer"),
        (format!("d{id}{hash}4:porti0e5:token1:xe"), "announce_peer"),
        (
            format!("d{id}{hash}4:porti65536e5:token1:xe"),
            "announce_peer",
        ),
        (format!("d{id}{hash}4:porti-1e5:token1:xe"), "announce_peer"),
        (format!("d{id}{hash}4:porti1ee"), "announce_peer"),
        (
            format!("d{id}{hash}4:porti1e5:token65:{}e", "x".repeat(65)),
            "announce_peer",
        ),
    ] {
        assert_eq!(code(&arguments, method), Refusal::PROTOCOL, "{arguments}");
    }
    assert_eq!(code(&format!("d{id}e"), "sample"), Refusal::UNKNOWN_METHOD);
}

#[test]
fn what_is_no_message_is_not_answered() {
    let long = format!(
        "d1:rd2:id20:abcdefghij0123456789e1:t33:{}1:y1:re",
        "t".repeat(33)
    );
    for packet in [
        "",
        "hello",
        "i5e",
        "le",
        "de",
        "d1:t2:aae",
        "d1:t2:aa1:y1:xe",
        "d1:t2:aa1:y1:re",
        "d1:rd2:id3:abce1:t2:aa1:y1:re",
        "d1:ele1:t2:aa1:y1:ee",
        "d1:ad2:id20:abcdefghij0123456789e1:q4:ping1:y1:qe",
        "d1:rd2:id20:abcdefghij0123456789e1:t2:aa1:y1:rejunk",
        &long,
    ] {
        assert_eq!(
            Message::read(packet.as_bytes()),
            Err(Unreadable::Noise),
            "{packet}"
        );
        let mut node = quiet_node(1);
        node.handle(at("5.5.5.5:5"), packet.as_bytes(), START);
        assert!(node.poll_send().is_none());
        assert_eq!(node.stats(START).ignored, 1);
    }
}

// One node

#[test]
fn a_node_answers_the_four_queries() {
    let mut node = quiet_node(1);
    let own = node.id();
    let from = at("5.5.5.5:5");
    let answer = exchange(&mut node, from, Question::Ping, START);
    assert_eq!(answer, Some(Body::Reply(Reply::new(own))));

    // It knows nobody yet, and says so.
    let target = TORRENT.into();
    let nobody = Reply {
        nodes: Some(CompactNodes::default()),
        ..Reply::new(own)
    };
    let answer = exchange(&mut node, from, Question::FindNode { target }, START);
    assert_eq!(answer, Some(Body::Reply(nobody)));

    let token = token(&mut node, from, START);
    let answer = exchange(&mut node, from, announce(6881, &token), START);
    assert_eq!(answer, Some(Body::Reply(Reply::new(own))));

    let question = Question::GetPeers { info_hash: TORRENT };
    let Some(Body::Reply(reply)) = exchange(&mut node, from, question, START) else {
        panic!("no reply");
    };
    assert_eq!(reply.values, Some(vec![at("5.5.5.5:6881")]));
    assert_eq!(reply.token, Some(token));
    assert_eq!(node.stats(START).stored_peers, 1);
}

#[test]
fn a_node_that_asks_is_pinged_and_known_once_it_answers() {
    let mut node = quiet_node(1);
    let from = at("5.5.5.5:5");
    node.handle(from, &query(ALICE, Question::Ping), START);
    let ping = sent(&mut node).pop().unwrap().1;
    assert!(matches!(&ping.body, Body::Query(query) if query.question == Question::Ping));
    assert_eq!(node.stats(START).nodes, 0);
    // Asking again brings no second ping while the first is under way.
    node.handle(from, &query(ALICE, Question::Ping), START);
    assert_eq!(sent(&mut node).len(), 1);

    let answer = message(&ping.transaction, Body::Reply(Reply::new(ALICE)));
    node.handle(from, &answer, START);
    assert_eq!(node.stats(START).good_nodes, 1);
    let target = ALICE;
    let answer = exchange(
        &mut node,
        at("6.6.6.6:6"),
        Question::FindNode { target },
        START,
    );
    let Some(Body::Reply(reply)) = answer else {
        panic!("no reply");
    };
    let known = Contact {
        id: ALICE,
        address: from,
    };
    assert_eq!(reply.nodes.unwrap().iter().collect::<Vec<_>>(), [known]);
}

#[test]
fn an_answer_nobody_asked_for_changes_nothing() {
    let mut node = quiet_node(1);
    let from = at("5.5.5.5:5");
    node.add_node(from, START);
    let ping = sent(&mut node).pop().unwrap().1;
    let mut wrong = ping.transaction.clone();
    wrong[0] ^= 1;
    let answer = |transaction: &[u8]| message(transaction, Body::Reply(Reply::new(ALICE)));
    let right = answer(&ping.transaction);
    // The wrong number, a longer one, a shorter one, and the right number
    // from the wrong port and from the wrong address.
    node.handle(from, &answer(&wrong), START);
    node.handle(
        from,
        &answer(&[&ping.transaction[..], b"x"].concat()),
        START,
    );
    node.handle(from, &answer(&ping.transaction[..2]), START);
    node.handle(at("5.5.5.5:6"), &right, START);
    node.handle(at("5.5.5.6:5"), &right, START);
    let stats = node.stats(START);
    assert_eq!(stats.ignored, 5);
    assert_eq!((stats.nodes, stats.replies_received), (0, 0));
    assert_eq!(stats.queries_sent, 1);
    // The right one still counts, but only once and only in time.
    node.handle(from, &right, START);
    assert_eq!(node.stats(START).good_nodes, 1);
    node.handle(from, &right, START);
    assert_eq!(node.stats(START).ignored, 6);
    assert!(node.poll_send().is_none());

    let mut late = quiet_node(1);
    late.add_node(from, START);
    let ping = sent(&mut late).pop().unwrap().1;
    late.tick(QUERY_TIMEOUT);
    late.handle(from, &answer(&ping.transaction), QUERY_TIMEOUT);
    assert_eq!(late.stats(QUERY_TIMEOUT).nodes, 0);
    assert_eq!(late.stats(QUERY_TIMEOUT).timeouts, 1);
}

#[test]
fn only_a_token_for_the_same_address_that_is_fresh_will_do() {
    let mut node = quiet_node(1);
    let (from, other) = (at("5.5.5.5:5"), at("5.5.5.6:5"));
    let first = token(&mut node, from, START);
    let mut try_at =
        |from, token: &[u8], now| is_accepted(exchange(&mut node, from, announce(1, token), now));
    assert!(!try_at(from, b"", START));
    assert!(!try_at(from, b"aoeusnth", START));
    assert!(!try_at(other, &first, START));
    assert!(try_at(from, &first, START));
    // The port may change behind a router, the address may not.
    assert!(try_at(at("5.5.5.5:99"), &first, START));
    // The secret turns with the first query after five minutes.
    assert!(try_at(from, &first, 5 * MINUTE));
    assert!(try_at(from, &first, 10 * MINUTE - SECOND));
    assert!(!try_at(from, &first, 10 * MINUTE));
    let second = token(&mut node, from, 11 * MINUTE);
    assert_ne!(first, second);
    assert_eq!(node.stats(START).stored_peers, 1);
}

#[test]
fn implied_port_takes_the_port_the_packet_came_from() {
    let mut node = quiet_node(1);
    let from = at("5.5.5.5:5005");
    let token = token(&mut node, from, START);
    let question = Question::AnnouncePeer {
        info_hash: TORRENT,
        port: 6881,
        implied_port: true,
        token,
    };
    assert!(is_accepted(exchange(&mut node, from, question, START)));
    let question = Question::GetPeers { info_hash: TORRENT };
    let Some(Body::Reply(reply)) = exchange(&mut node, from, question, START) else {
        panic!("no reply");
    };
    assert_eq!(reply.values, Some(vec![from]));
}

#[test]
fn an_address_gets_ten_answers_a_second_whatever_its_port() {
    let mut node = quiet_node(1);
    let mut answers = |ip: &str, now| {
        for port in 1..=100 {
            let from = SocketAddrV4::new(ip.parse().unwrap(), port);
            node.handle(from, &query(ALICE, Question::Ping), now);
        }
        // A query that cannot be read counts as well.
        node.handle(at(&format!("{ip}:1")), b"d1:q1:x1:t1:x1:y1:qe", now);
        sent(&mut node)
            .iter()
            .filter(|(_, message)| !matches!(message.body, Body::Query(_)))
            .count() as u32
    };
    assert_eq!(answers("5.5.5.5", START), MAX_REPLIES_PER_ADDRESS);
    assert_eq!(answers("5.5.5.5", SECOND / 2), 0);
    assert_eq!(answers("6.6.6.6", SECOND / 2), MAX_REPLIES_PER_ADDRESS);
    assert_eq!(answers("5.5.5.5", SECOND), MAX_REPLIES_PER_ADDRESS);
    let stats = node.stats(SECOND);
    assert_eq!(stats.limited, 4 * 101 - 30);
    assert_eq!(stats.replies_sent, 30);
}

#[test]
fn an_answer_fits_a_packet_and_is_not_much_larger_than_need_be() {
    let mut node = quiet_node(1);
    fill_table(&mut node, 300, START);
    let mut largest = 0;
    for n in 0..200 {
        let from = at(&format!("5.5.{n}.5:6881"));
        let token = token(&mut node, from, START);
        node.handle(from, &query(ALICE, announce(1, &token)), START);
        node.handle(
            from,
            &query(ALICE, Question::GetPeers { info_hash: TORRENT }),
            START,
        );
        let packets = std::iter::from_fn(|| node.poll_send()).map(|(_, packet)| packet.len());
        largest = largest.max(packets.max().unwrap());
    }
    println!("the largest packet has {largest} bytes");
    assert!((600..1_000).contains(&largest), "{largest}");
}

/// Lets `count` nodes with random ids, each in a network of its own, ask
/// `node` something and answer its ping. Gives how many were pinged.
fn fill_table(node: &mut Node, count: u32, now: Duration) -> usize {
    let mut random = Random::new(99);
    let mut pinged = 0;
    for n in 0..count {
        let mut id = [0; 20];
        id.fill_with(|| random.byte());
        let id = NodeId::new(id);
        let [_, b, c, d] = n.to_be_bytes();
        let from = SocketAddrV4::new(Ipv4Addr::new(20 + b, c, d, 1), 6881);
        node.handle(from, &query(id, Question::Ping), now);
        for (to, packet) in sent(node) {
            if matches!(packet.body, Body::Query(_)) {
                pinged += 1;
                let answer = message(&packet.transaction, Body::Reply(Reply::new(id)));
                node.handle(to, &answer, now);
            }
        }
    }
    pinged
}

#[test]
fn one_host_cannot_fill_the_table() {
    let mut node = quiet_node(1);
    let mut random = Random::new(5);
    // Different ids at different ports of one address, then of one network.
    // It is patient, so the limit on answers does not stop it.
    for n in 0..2_000_u32 {
        let now = SECOND * n;
        let last = if n < 1_000 { 5 } else { (n % 250) as u8 };
        let from = SocketAddrV4::new(Ipv4Addr::new(5, 5, 5, last), 1_000 + n as u16);
        let mut id = [0; 20];
        id.fill_with(|| random.byte());
        let id = NodeId::new(id);
        node.handle(from, &query(id, Question::Ping), now);
        for (to, packet) in sent(&mut node) {
            if matches!(packet.body, Body::Query(_)) && to == from {
                let answer = message(&packet.transaction, Body::Reply(Reply::new(id)));
                node.handle(to, &answer, now);
            }
        }
        node.tick(now);
        let limit = if n < 1_000 { 2 } else { 4 };
        assert!(node.stats(now).nodes <= limit);
    }
    assert_eq!(node.stats(2_000 * SECOND).nodes, 4);
}

#[test]
fn addresses_of_local_networks_are_not_dealt_with_by_default() {
    let bootstrap = vec![at("127.0.0.1:1"), at("192.168.0.1:1"), at("8.8.8.8:0")];
    let mut options = NodeOptions::default();
    options.bootstrap = bootstrap.clone();
    let mut strict = node(1, options.clone(), START);
    options.rules = AddressRules::Local;
    let mut local = node(1, options, START);
    for (node, expected) in [(&mut strict, 0), (&mut local, 2)] {
        node.find_peers(TORRENT, START);
        assert_eq!(sent(node).len(), expected);
        for address in &bootstrap {
            node.add_node(*address, START);
            node.handle(*address, &query(ALICE, Question::Ping), START);
        }
    }
    assert!(strict.poll_send().is_none());
    assert_eq!(strict.stats(START).ignored, 3);
    assert_eq!(local.stats(START).replies_sent, 2);
}

#[test]
fn a_node_looks_after_itself_in_time() {
    let mut node = quiet_node(1);
    let known = fill_table(&mut node, 200, START);
    assert!(known > 20, "{known}");
    assert!(node.stats(START).good_nodes >= 20);
    // Nobody answers from here on. After 15 minutes the buckets are
    // refreshed, and the nodes turn out to be gone.
    let mut now = START;
    while now < 40 * MINUTE {
        now = node.next_tick();
        node.tick(now);
        assert!(node.next_tick() > now, "it would never sleep");
        while node.poll_send().is_some() {}
    }
    let stats = node.stats(now);
    assert_eq!(stats.good_nodes, 0);
    assert_eq!(stats.replies_received, known as u64);
    assert_eq!(stats.queries_sent, stats.timeouts + stats.replies_received);
    // It keeps trying, but ever less often.
    assert!((50..600).contains(&stats.timeouts), "{}", stats.timeouts);
    // What it saves is still something to start from.
    assert_eq!(node.saved(now).nodes.len(), 8);

    // The network is back: one answer, and it goes on from there.
    let (to, ask) = loop {
        now = node.next_tick();
        node.tick(now);
        if let Some(query) = sent(&mut node).pop() {
            break query;
        }
    };
    let answer = message(&ask.transaction, Body::Reply(Reply::new(ALICE)));
    node.handle(to, &answer, now);
    assert_eq!(node.stats(now).good_nodes, 1);
}

#[test]
fn a_node_with_a_new_id_in_every_answer_brings_no_flood_of_joins() {
    let mut options = NodeOptions::default();
    options.bootstrap = vec![at("6.6.6.1:1"), at("6.6.7.1:1"), at("6.6.8.1:1")];
    let bootstrap = options.bootstrap.clone();
    let mut node = node(1, options, START);
    let mut random = Random::new(3);
    let restless = at("5.5.5.5:5");
    node.add_node(restless, START);
    let mut now = START;
    let (mut asked, mut answers) = (0, 0);
    while now < 10 * MINUTE {
        let packets = sent(&mut node);
        if packets.is_empty() {
            now = node.next_tick();
            node.tick(now);
        }
        for (to, ask) in packets {
            asked += usize::from(bootstrap.contains(&to));
            if to == restless {
                answers += 1;
                let mut id = [0; 20];
                id.fill_with(|| random.byte());
                let reply = Reply::new(NodeId::new(id));
                node.handle(to, &message(&ask.transaction, Body::Reply(reply)), now);
            }
        }
    }
    println!("{asked} queries to three bootstrap nodes, {answers} answers");
    assert!(answers > 5);
    // It tries to join after 0, 15, 45, 105, 225 and 465 seconds, and once
    // more if the first node of all comes in between.
    assert!(asked <= 7 * bootstrap.len(), "{asked}");
}

#[test]
fn a_node_that_refuses_an_announce_is_still_a_good_one() {
    let mut options = NodeOptions::default();
    let from = at("5.5.5.5:5");
    options.bootstrap = vec![from];
    let mut node = node(1, options, START);
    let lookup = node.announce(TORRENT, port(6881), START);
    let ask = sent(&mut node).pop().unwrap().1;
    let reply = Reply {
        token: Some(b"token".to_vec()),
        ..Reply::new(ALICE)
    };
    node.handle(from, &message(&ask.transaction, Body::Reply(reply)), START);
    let announce = sent(&mut node).pop().unwrap().1;
    let expected = Question::AnnouncePeer {
        info_hash: TORRENT,
        port: 6881,
        implied_port: false,
        token: b"token".to_vec(),
    };
    assert!(matches!(&announce.body, Body::Query(query) if query.question == expected));
    let refusal = Refusal {
        code: Refusal::PROTOCOL,
        text: "bad token".to_owned(),
    };
    let refusal = message(&announce.transaction, Body::Error(refusal));
    node.handle(from, &refusal, START);
    let Some(Event::Finished { lookup: id, report }) = node.poll_event() else {
        panic!("the lookup should be over");
    };
    assert_eq!(id, lookup);
    assert_eq!((report.announced_to, report.accepted), (1, 0));
    assert_eq!(node.stats(START).good_nodes, 1);
    assert_eq!(node.stats(START).timeouts, 0);
}

#[test]
fn many_lookups_wait_for_their_turn_and_can_be_cancelled() {
    let mut options = NodeOptions::default();
    options.bootstrap = vec![at("5.5.5.5:5")];
    let mut node = node(1, options, START);
    let lookups: Vec<LookupId> = (0..40)
        .map(|n| node.find_peers(InfoHash::of(&[n]), START))
        .collect();
    assert_eq!(sent(&mut node).len(), MAX_LOOKUPS);
    assert_eq!(node.stats(START).lookups, 40);
    node.cancel(lookups[0], START);
    node.cancel(lookups[39], START);
    node.cancel(lookups[39], START);
    assert_eq!(sent(&mut node).len(), 1);
    let mut now = START;
    let mut ended = BTreeSet::new();
    while ended.len() < 38 {
        now += QUERY_TIMEOUT;
        node.tick(now);
        while let Some(event) = node.poll_event() {
            let Event::Finished { lookup, report } = event else {
                panic!("{event:?}");
            };
            assert_eq!((report.queries, report.answers), (1, 0));
            assert!(ended.insert(lookup));
        }
        assert!(now < MINUTE);
    }
    assert!(!ended.contains(&lookups[0]) && !ended.contains(&lookups[39]));
}

#[test]
fn a_system_without_random_bytes_is_an_error_and_not_a_panic() {
    struct Dry(u32);
    impl allmedia_torrent::dht::RandomBytes for Dry {
        fn fill(&mut self, bytes: &mut [u8]) -> Result<(), allmedia_torrent::NoRandomBytes> {
            self.0 = self
                .0
                .checked_sub(1)
                .ok_or(allmedia_torrent::NoRandomBytes)?;
            bytes.fill(7);
            Ok(())
        }
    }
    let mut options = NodeOptions::default();
    options.bootstrap = vec![at("5.5.5.5:5")];
    assert!(Node::new(options.clone(), Dry(0), START).is_err());
    // Enough for the id and the first secret, not for a query.
    let mut node = Node::new(options, Dry(2), START).unwrap();
    node.find_peers(TORRENT, START);
    assert!(matches!(node.poll_event(), Some(Event::Finished { .. })));
    let mut now = START;
    for _ in 0..200 {
        now = node.next_tick().max(now + SECOND);
        node.tick(now);
        node.handle(
            at("6.6.6.6:6"),
            &query(ALICE, Question::GetPeers { info_hash: TORRENT }),
            now,
        );
    }
    assert!(
        sent(&mut node)
            .iter()
            .all(|(_, message)| matches!(message.body, Body::Reply(_)))
    );
}

// Saved state

#[test]
fn saved_state_is_read_back_and_used() {
    let mut first = quiet_node(1);
    fill_table(&mut first, 100, START);
    let good = first.stats(START).good_nodes;
    let bytes = first.saved(START).to_bytes();
    let saved = Saved::from_bytes(&bytes).unwrap();
    assert_eq!(saved, first.saved(START));
    assert_eq!(saved.nodes.len(), good);

    let mut options = NodeOptions::default();
    options.saved = Some(saved);
    let mut second = node(2, options, START);
    assert_eq!(second.id(), first.id());
    let stats = second.stats(START);
    assert_eq!((stats.nodes, stats.good_nodes), (good, 0));
    // It starts by asking the nodes it knew.
    second.tick(START);
    assert_eq!(sent(&mut second).len(), 3);
}

/// Runs a node until this lookup is over. Only the nodes in `alive` answer,
/// and all they know is `peer`. Gives the addresses that were asked, each
/// with the time, and the report.
fn run_alone(
    node: &mut Node,
    lookup: LookupId,
    alive: &[Contact],
    peer: SocketAddrV4,
    now: Duration,
) -> (Vec<(Duration, SocketAddrV4)>, Report) {
    let answer = |to| {
        let contact = alive.iter().find(|contact| contact.address == to)?;
        Some(Reply {
            values: Some(vec![peer]),
            ..Reply::new(contact.id)
        })
    };
    run_with(node, lookup, answer, now)
}

/// The same with whatever `answer` gives for the address that was asked.
fn run_with(
    node: &mut Node,
    lookup: LookupId,
    answer: impl Fn(SocketAddrV4) -> Option<Reply>,
    mut now: Duration,
) -> (Vec<(Duration, SocketAddrV4)>, Report) {
    let mut asked = Vec::new();
    let mut packets = VecDeque::new();
    loop {
        packets.extend(sent(node));
        while let Some((to, ask)) = packets.pop_front() {
            let Body::Query(query) = &ask.body else {
                panic!("nobody asked it anything");
            };
            if !matches!(query.question, Question::GetPeers { .. }) {
                continue;
            }
            asked.push((now, to));
            if let Some(reply) = answer(to) {
                let reply = message(&ask.transaction, Body::Reply(reply));
                node.handle(to, &reply, now);
                packets.extend(sent(node));
            }
        }
        while let Some(event) = node.poll_event() {
            if let Event::Finished { lookup: id, report } = event
                && id == lookup
            {
                return (asked, report);
            }
        }
        now = node.next_tick();
        node.tick(now);
        assert!(now < 5 * MINUTE, "the lookup does not end");
    }
}

/// A node that starts with the saved nodes of an earlier run.
fn restored(bootstrap: Vec<SocketAddrV4>) -> (Node, Vec<Contact>) {
    let mut first = quiet_node(1);
    fill_table(&mut first, 300, START);
    let saved = first.saved(START);
    let mut nodes = saved.nodes.clone();
    assert!(nodes.len() > 40, "{}", nodes.len());
    let target = NodeId::from(TORRENT);
    nodes.sort_by_key(|contact| contact.id.distance(&target));
    let mut options = NodeOptions::default();
    options.bootstrap = bootstrap;
    options.saved = Some(saved);
    (node(2, options, START), nodes)
}

const PEER: SocketAddrV4 = SocketAddrV4::new(Ipv4Addr::new(8, 8, 8, 8), 8);

#[test]
fn a_lookup_goes_on_when_the_closest_saved_nodes_are_gone() {
    // All but one, and that is neither among the closest nor the last.
    let (mut node, known) = restored(Vec::new());
    let lookup = node.find_peers(TORRENT, START);
    let (_, report) = run_alone(&mut node, lookup, &known[20..21], PEER, START);
    assert_eq!((report.answers, report.peers), (1, 1));

    // If nobody is left, it has at least asked everybody once.
    let (mut node, known) = restored(Vec::new());
    let lookup = node.find_peers(TORRENT, START);
    let (asked, report) = run_alone(&mut node, lookup, &[], PEER, START);
    assert_eq!((report.queries, report.answers), (known.len(), 0));
    let asked: BTreeSet<SocketAddrV4> = asked.into_iter().map(|(_, to)| to).collect();
    assert_eq!(asked, known.iter().map(|contact| contact.address).collect());
}

#[test]
fn a_bootstrap_node_helps_soon_when_the_saved_nodes_are_gone() {
    let bootstrap = Contact {
        id: ALICE,
        address: at("5.5.5.5:5"),
    };
    let (mut node, _) = restored(vec![bootstrap.address]);
    let lookup = node.find_peers(TORRENT, START);
    let (asked, report) = run_alone(&mut node, lookup, &[bootstrap], PEER, START);
    assert_eq!(report.peers, 1);
    let when = asked.iter().find(|(_, to)| *to == bootstrap.address);
    assert_eq!(when, Some(&(QUERY_TIMEOUT, bootstrap.address)));
}

#[test]
fn a_lookup_asks_no_address_twice_not_even_a_bootstrap_node() {
    let (mut most, mut named) = (0, 0);
    for seed in 0..200 {
        let mut random = Random::new(seed);
        // The bootstrap nodes are part of the network, as they are out there.
        // Some nodes do not answer, and those that do name the eight closest
        // to the torrent, which may be the ones that are being asked.
        let network: Vec<Contact> = (1..=1 + random.below(30) as u8)
            .map(|n| Contact {
                id: NodeId::new(std::array::from_fn(|_| random.byte())),
                address: SocketAddrV4::new(Ipv4Addr::new(11, 0, n, 1), 6881),
            })
            .collect();
        let silent: Vec<bool> = network.iter().map(|_| random.one_in(4)).collect();
        let mut closest = network.clone();
        closest.sort_by_key(|contact| contact.id.distance(&NodeId::from(TORRENT)));
        closest.truncate(8);
        let answer = |to| {
            let place = network.iter().position(|contact| contact.address == to)?;
            (!silent[place]).then(|| Reply {
                nodes: Some(closest.iter().copied().collect()),
                ..Reply::new(network[place].id)
            })
        };
        let mut options = NodeOptions::default();
        let bootstrap = network.iter().take(4).map(|contact| contact.address);
        options.bootstrap = bootstrap.collect();
        named += options
            .bootstrap
            .iter()
            .filter(|address| closest.iter().any(|contact| contact.address == **address))
            .count();
        let mut node = node(seed, options, START);
        let lookup = node.find_peers(TORRENT, START);
        let (asked, report) = run_with(&mut node, lookup, answer, START);
        let addresses: BTreeSet<SocketAddrV4> = asked.iter().map(|(_, to)| *to).collect();
        assert_eq!(addresses.len(), asked.len(), "seed {seed}: {asked:?}");
        assert_eq!(report.queries, asked.len(), "seed {seed}");
        // Whoever answers names the closest ones, and it has found those that
        // are there.
        for contact in closest.iter().filter(|_| report.answers > 0) {
            let place = network.iter().position(|other| other == contact).unwrap();
            assert_ne!(
                report.closest.contains(contact),
                silent[place],
                "seed {seed}"
            );
        }
        most = most.max(report.queries);
    }
    println!("at most {most} queries, {named} bootstrap nodes among the closest");
    assert!(named > 100);
}

#[test]
fn all_holders_are_asked_when_two_machines_name_each_other() {
    // All this node ever hears of the network is one reply. It names the
    // attacker and the four nodes that have the peer.
    let holders: Vec<Contact> = (1..=4)
        .map(|n| {
            let mut id = *NodeId::from(TORRENT).as_bytes();
            id[1] ^= n;
            Contact {
                id: NodeId::new(id),
                address: SocketAddrV4::new(Ipv4Addr::new(11, 0, n, 1), 6881),
            }
        })
        .collect();
    let bootstrap = at("5.5.5.5:5");
    for (as_named, most) in [(true, 30), (false, MAX_QUERIES)] {
        let attacker = Attacker { as_named };
        let mut options = NodeOptions::default();
        options.bootstrap = vec![bootstrap];
        let mut node = node(1, options, START);
        let lookup = node.find_peers(TORRENT, START);
        let question = Question::GetPeers { info_hash: TORRENT };
        let answer = |to| {
            if to == bootstrap {
                return Some(Reply {
                    nodes: Some(Attacker::known().chain(holders.clone()).collect()),
                    ..Reply::new(ALICE)
                });
            }
            let holder = holders.iter().find(|holder| holder.address == to);
            let reply = holder.map(|holder| Reply {
                values: Some(vec![PEER]),
                ..Reply::new(holder.id)
            });
            reply.or_else(|| attacker.answer(to, &question))
        };
        let (asked, report) = run_with(&mut node, lookup, answer, START);
        for holder in &holders {
            let is_holder = |(_, to): &(Duration, SocketAddrV4)| *to == holder.address;
            assert!(asked.iter().any(is_holder), "{}", holder.address);
            assert!(report.closest.contains(holder), "{}", holder.address);
        }
        assert_eq!(report.peers, 1);
        assert!(report.queries <= most, "{}", report.queries);
    }
}

#[test]
fn damaged_state_gives_nothing_and_does_not_panic() {
    let mut node = quiet_node(1);
    fill_table(&mut node, 50, START);
    let bytes = node.saved(START).to_bytes();
    for length in 0..bytes.len() {
        assert_eq!(Saved::from_bytes(&bytes[..length]), None);
    }
    for index in 0..bytes.len() {
        let mut damaged = bytes.clone();
        damaged[index] ^= 0x10;
        assert_eq!(Saved::from_bytes(&damaged), None);
    }
    assert_eq!(Saved::from_bytes(&[&bytes[..], b"x"].concat()), None);

    // With a checksum that is right the content still has to be.
    let with_sum = |content: &[u8]| {
        let sum = InfoHash::of(content);
        Saved::from_bytes(&[content, sum.as_ref()].concat())
    };
    let content = &bytes[..bytes.len() - 20];
    assert!(with_sum(content).is_some());
    assert_eq!(with_sum(b""), None);
    assert_eq!(with_sum(&content[..content.len() - 1]), None);
    let changed = |index: usize, value: u8| {
        let mut content = content.to_vec();
        content[index] = value;
        with_sum(&content)
    };
    assert_eq!(changed(0, b'B'), None);
    assert_eq!(changed(6, 2), None, "a version of the future");
    assert_eq!(changed(27, 0xff), None, "too many nodes");
}

#[test]
fn bootstrap_nodes_that_come_later_reach_the_lookups_under_way() {
    let bootstrap = Contact {
        id: ALICE,
        address: at("5.5.5.5:5"),
    };
    // They come while the saved nodes are being asked.
    let (mut node, _) = restored(Vec::new());
    let lookup = node.find_peers(TORRENT, START);
    node.add_bootstrap([bootstrap.address], SECOND / 20);
    let (asked, report) = run_alone(&mut node, lookup, &[bootstrap], PEER, START);
    assert_eq!(report.peers, 1);
    assert!(asked.contains(&(QUERY_TIMEOUT, bootstrap.address)));

    // They come when there is nobody left to ask.
    let mut node = quiet_node(1);
    node.expect_bootstrap(true, START);
    let lookup = node.find_peers(TORRENT, START);
    for second in 0..60 {
        node.tick(SECOND * second);
        assert!(node.poll_send().is_none());
        assert!(node.poll_event().is_none(), "it should wait");
    }
    node.add_bootstrap([bootstrap.address], MINUTE);
    node.expect_bootstrap(false, MINUTE);
    let (asked, report) = run_alone(&mut node, lookup, &[bootstrap], PEER, MINUTE);
    assert_eq!(asked, [(MINUTE, bootstrap.address)]);
    assert_eq!(report.peers, 1);
}

#[test]
fn a_lookup_ends_when_no_bootstrap_node_is_to_come() {
    let mut node = quiet_node(1);
    node.expect_bootstrap(true, START);
    let lookup = node.find_peers(TORRENT, START);
    let cancelled = node.find_peers(TORRENT, START);
    assert!(node.poll_event().is_none());
    node.cancel(cancelled, START);
    node.expect_bootstrap(false, SECOND);
    let Some(Event::Finished {
        lookup: ended,
        report,
    }) = node.poll_event()
    else {
        panic!("the lookup should be over");
    };
    assert_eq!((ended, report), (lookup, Report::default()));
    assert!(node.poll_event().is_none());
}

#[test]
fn any_number_of_lookups_can_end_at_once() {
    const LOOKUPS: usize = 100_000;
    // Started without a network: all of them wait for a bootstrap node, and
    // then there is none.
    let wait_in_vain = || {
        let mut node = quiet_node(1);
        node.expect_bootstrap(true, START);
        let lookups: Vec<LookupId> = (0..LOOKUPS)
            .map(|n| node.find_peers(InfoHash::of(&n.to_be_bytes()), START))
            .collect();
        assert_eq!(node.stats(START).lookups, LOOKUPS);
        assert!(node.poll_event().is_none());
        node.expect_bootstrap(false, SECOND);
        assert_eq!(node.stats(SECOND).lookups, 0);
        let ended: Vec<LookupId> = std::iter::from_fn(|| node.poll_event())
            .map(|event| match event {
                Event::Finished { lookup, .. } => lookup,
                other => panic!("{other:?}"),
            })
            .collect();
        assert_eq!(ended, lookups);
    };
    // An eighth of the stack a thread of the runtime has.
    std::thread::Builder::new()
        .stack_size(256 * 1024)
        .spawn(wait_in_vain)
        .unwrap()
        .join()
        .unwrap();
}

// Hostile input

/// Nodes with something to lose: a full table, lookups under way.
fn busy_node(seed: u64) -> Node {
    let mut node = quiet_node(seed);
    fill_table(&mut node, 200, START);
    node.find_peers(TORRENT, START);
    node.announce(InfoHash::of(b"x"), port(6881), START);
    node
}

#[test]
fn random_and_damaged_packets_do_no_harm() {
    let mut random = Random::new(1);
    let mut node = busy_node(1);
    let queries: Vec<(SocketAddrV4, Message)> = sent(&mut node);
    let nodes: CompactNodes = (0..8_u8)
        .map(|n| Contact {
            id: NodeId::new([n; 20]),
            address: at(&format!("7.7.{n}.7:7")),
        })
        .collect();
    let full = Reply {
        nodes: Some(nodes),
        values: Some(vec![at("8.8.8.8:8"); 5]),
        token: Some(b"token".to_vec()),
        ..Reply::new(ALICE)
    };
    let samples: Vec<Vec<u8>> = [
        Question::Ping,
        Question::GetPeers { info_hash: TORRENT },
        announce(1, b"12345678"),
    ]
    .map(|question| query(ALICE, question))
    .into_iter()
    .chain(
        queries
            .iter()
            .map(|(_, query)| message(&query.transaction, Body::Reply(full.clone()))),
    )
    .collect();

    for round in 0..50_000_u32 {
        let now = Duration::from_millis(u64::from(round) * 20);
        let mut packet = if random.one_in(5) {
            (0..random.below(200)).map(|_| random.byte()).collect()
        } else {
            random.pick(&samples).clone()
        };
        for _ in 0..random.below(4) {
            if packet.is_empty() {
                break;
            }
            let index = random.below(packet.len());
            match random.below(4) {
                0 => packet[index] = random.byte(),
                1 => packet.truncate(index),
                2 => packet.insert(index, *random.pick(b"dlei0123456789:")),
                _ => {
                    packet.remove(index);
                }
            }
        }
        let from = match queries.get(random.below(queries.len() * 2)) {
            Some((to, _)) => *to,
            None => SocketAddrV4::new((random.next() as u32).into(), random.next() as u16),
        };
        node.handle(from, &packet, now);
        if random.one_in(10) {
            node.tick(now);
        }
        while node.poll_send().is_some() {}
        while node.poll_event().is_some() {}
    }
    assert!(node.stats(START).nodes <= 1_280);
}

#[test]
fn a_reply_with_huge_lists_counts_for_no_more_than_an_honest_one() {
    let mut options = NodeOptions::default();
    options.bootstrap = vec![at("5.5.5.5:5")];
    let mut node = node(1, options, START);
    node.find_peers(TORRENT, START);
    let (to, ask) = sent(&mut node).pop().unwrap();
    // Made by hand, because it is larger than what is read.
    let reply = |peers: usize, contacts: usize| {
        let entry = |n: usize| {
            let [.., c, d] = n.to_be_bytes();
            Item::from(vec![9, 9, c, d, 1, 1])
        };
        let nodes: Vec<u8> = (0..contacts)
            .flat_map(|n| {
                let id = InfoHash::of(&n.to_be_bytes()).into();
                let [.., c, d] = n.to_be_bytes();
                let address = SocketAddrV4::new(Ipv4Addr::new(9, c, d, 1), 1);
                Contact { id, address }.to_compact()
            })
            .collect();
        let reply = Item::dict([
            ("id", Item::from(ALICE.as_ref())),
            ("nodes", Item::from(nodes)),
            ("token", Item::from("t")),
            ("values", Item::list((0..peers).map(entry))),
        ]);
        Item::dict([
            ("t", Item::from(&ask.transaction[..])),
            ("y", Item::from("r")),
            ("r", reply),
        ])
        .encode()
    };
    let huge = reply(5_000, 2_000);
    assert!(huge.len() > MAX_PACKET);
    node.handle(to, &huge, START);
    assert_eq!(node.stats(START).ignored, 1);
    // The most that fits. Of 60 nodes, eight are taken in.
    let large = reply(20, 60);
    assert!((1_700..=MAX_PACKET).contains(&large.len()));
    node.handle(to, &large, START);
    let Some(Event::Peers { peers, .. }) = node.poll_event() else {
        panic!("no peers");
    };
    assert_eq!(peers.len(), 20);
    while node.poll_event().is_none() {
        node.tick(node.next_tick());
    }
    let asked = sent(&mut node)
        .into_iter()
        .filter(|(to, message)| {
            to.ip().octets()[0] == 9
                && matches!(&message.body, Body::Query(query)
                    if matches!(query.question, Question::GetPeers { .. }))
        })
        .count();
    assert_eq!(asked, 8);
}

#[test]
fn thousands_of_announces_stay_within_the_limits() {
    let mut node = quiet_node(1);
    let mut now = START;
    let mut accepted = 0_usize;
    let mut refused = 0_usize;
    for n in 0..30_000_u32 {
        // Ten thousandths of a second between two announces.
        now += Duration::from_millis(10);
        let [_, b, c, d] = n.to_be_bytes();
        let from = SocketAddrV4::new(Ipv4Addr::new(30 + b, c, d, 1), 6881);
        // Half of them for one torrent, the others for one each.
        let info_hash = if n % 2 == 0 {
            TORRENT
        } else {
            InfoHash::of(&n.to_be_bytes())
        };
        let token = token(&mut node, from, now);
        let question = Question::AnnouncePeer {
            info_hash,
            port: 6881,
            implied_port: false,
            token,
        };
        match exchange(&mut node, from, question, now) {
            Some(Body::Reply(_)) => accepted += 1,
            Some(Body::Error(refusal)) => {
                assert_eq!(refusal.code, Refusal::SERVER);
                refused += 1;
            }
            other => panic!("{other:?}"),
        }
        assert!(node.stats(now).stored_peers <= MAX_STORED_PEERS);
    }
    assert_eq!(accepted + refused, 30_000);
    assert_eq!(node.stats(now).stored_peers, MAX_STORED_PEERS);
    // The torrent everybody wants has the newest hundred; the rest had room
    // until all was full.
    assert_eq!(refused, 15_000 - (MAX_STORED_PEERS - MAX_PEERS_PER_TORRENT));
    node.tick(now + PEER_LIFE);
    assert_eq!(node.stats(now + PEER_LIFE).stored_peers, 0);
}

// A network in memory

/// Two machines, each with one address, that answer at every port. A port is
/// closer to [`TORRENT`] the higher it is, and who asks one for its peers is
/// told of eight closer ones at the other machine.
#[derive(Clone, Copy)]
struct Attacker {
    /// The ports have the ids they are named with. Else they turn out to be
    /// farther away, but still closer than all honest nodes.
    as_named: bool,
}

impl Attacker {
    const MACHINES: [Ipv4Addr; 2] = [Ipv4Addr::new(66, 6, 6, 6), Ipv4Addr::new(77, 7, 7, 7)];

    /// The ports of each that make themselves known.
    const PORTS: [u16; 2] = [1, 2];

    fn has(address: SocketAddrV4) -> bool {
        Self::MACHINES.contains(address.ip())
    }

    /// What is at this port of a machine. Its id has the first four bytes in
    /// common with the torrent, as no random id among hundreds has.
    fn contact(machine: usize, port: u16) -> Contact {
        let mut id = *NodeId::from(TORRENT).as_bytes();
        let distance = u32::MAX - 2 * u32::from(port) - machine as u32;
        for (byte, distance) in id[4..].iter_mut().zip(distance.to_be_bytes()) {
            *byte ^= distance;
        }
        Contact {
            id: NodeId::new(id),
            address: SocketAddrV4::new(Self::MACHINES[machine], port),
        }
    }

    /// The nodes that make themselves known: two of each machine.
    fn known() -> impl Iterator<Item = Contact> {
        (0..2).flat_map(|machine| Self::PORTS.map(|port| Self::contact(machine, port)))
    }

    /// The answer to a query, if it was sent to one of the machines.
    fn answer(self, to: SocketAddrV4, question: &Question) -> Option<Reply> {
        let machine = Self::MACHINES.iter().position(|ip| ip == to.ip())?;
        let mut id = *Self::contact(machine, to.port()).id.as_bytes();
        if !self.as_named && !Self::PORTS.contains(&to.port()) {
            id[3] ^= 1;
        }
        let mut reply = Reply::new(NodeId::new(id));
        if matches!(question, Question::GetPeers { .. }) {
            let closer = to.port() + 1..=to.port() + 8;
            let closer = closer.map(|port| Self::contact(1 - machine, port));
            reply.nodes = Some(closer.collect());
            reply.token = Some(b"welcome".to_vec());
        }
        Some(reply)
    }
}

/// Hundreds of nodes, the packets between them, and a clock that jumps from
/// one event to the next.
struct World {
    now: Duration,
    random: Random,
    nodes: Vec<Node>,
    /// These neither hear nor send anything any more.
    silent: Vec<bool>,
    addresses: BTreeMap<SocketAddrV4, usize>,
    /// What happens when. The number keeps the order of what happens at the
    /// same time.
    agenda: BinaryHeap<Reverse<(Duration, u64, Entry)>>,
    entries: u64,
    /// When each node is on the agenda for its next tick.
    ticks: Vec<Duration>,
    packets: u64,
    attacker: Option<Attacker>,
}

#[derive(PartialEq, Eq, PartialOrd, Ord)]
enum Entry {
    Tick(usize),
    Packet {
        from: SocketAddrV4,
        to: SocketAddrV4,
        packet: Vec<u8>,
    },
}

/// The address of a node: each has a network of its own.
fn address(index: usize) -> SocketAddrV4 {
    let [.., c, d] = index.to_be_bytes();
    SocketAddrV4::new(Ipv4Addr::new(11, c, d, 1), 6881)
}

impl World {
    /// `count` nodes that join one after the other and know the first one.
    fn new(seed: u64, count: usize) -> Self {
        let mut world = Self {
            now: START,
            random: Random::new(seed),
            nodes: Vec::new(),
            silent: Vec::new(),
            addresses: BTreeMap::new(),
            agenda: BinaryHeap::new(),
            entries: 0,
            ticks: Vec::new(),
            packets: 0,
            attacker: None,
        };
        for _ in 0..count {
            world.join(None);
        }
        world.run_for(30 * SECOND);
        world
    }

    /// One more node, with this id or a random one.
    fn join(&mut self, id: Option<NodeId>) {
        let index = self.nodes.len();
        let mut options = NodeOptions::default();
        options.bootstrap = (index > 0).then(|| address(0)).into_iter().collect();
        options.saved = id.map(|id| Saved {
            id,
            nodes: Vec::new(),
        });
        let seed = self.random.next();
        self.nodes.push(node(seed, options, self.now));
        self.silent.push(false);
        self.ticks.push(Duration::MAX);
        self.addresses.insert(address(index), index);
        self.settle(index);
        self.run_for(Duration::from_millis(100));
    }

    fn note(&mut self, at: Duration, entry: Entry) {
        self.entries += 1;
        self.agenda.push(Reverse((at, self.entries, entry)));
    }

    fn send(&mut self, from: SocketAddrV4, to: SocketAddrV4, packet: Vec<u8>) {
        let delay = Duration::from_millis(5 + self.random.below(150) as u64);
        self.note(self.now + delay, Entry::Packet { from, to, packet });
    }

    /// Sends what a node has to send, and notes when it wants to be woken.
    fn settle(&mut self, index: usize) {
        while let Some((to, packet)) = self.nodes[index].poll_send() {
            self.packets += 1;
            self.send(address(index), to, packet);
        }
        let tick = self.nodes[index].next_tick();
        if tick < self.ticks[index] {
            self.ticks[index] = tick;
            self.note(tick, Entry::Tick(index));
        }
    }

    /// Lets an attacker ping every node, so that it is pinged back and gets
    /// into their tables like anybody else.
    fn attack(&mut self, attacker: Attacker) {
        self.attacker = Some(attacker);
        for index in 0..self.nodes.len() {
            for contact in Attacker::known() {
                let ping = query(contact.id, Question::Ping);
                self.send(contact.address, address(index), ping);
            }
        }
        self.run_for(30 * SECOND);
    }

    /// The next thing that happens, unless it is after `end`.
    fn step(&mut self, end: Duration) -> bool {
        if !matches!(self.agenda.peek(), Some(Reverse((at, ..))) if *at <= end) {
            self.now = end;
            return false;
        }
        let Some(Reverse((at, _, entry))) = self.agenda.pop() else {
            return false;
        };
        self.now = self.now.max(at);
        if let Some(attacker) = self.attacker
            && let Entry::Packet { from, to, packet } = &entry
            && let Ok(message) = Message::read(packet)
            && let Body::Query(query) = &message.body
            && let Some(reply) = attacker.answer(*to, &query.question)
        {
            let reply = self::message(&message.transaction, Body::Reply(reply));
            self.send(*to, *from, reply);
        }
        let index = match &entry {
            Entry::Tick(index) => Some(*index),
            Entry::Packet { to, .. } => self.addresses.get(to).copied(),
        };
        let Some(index) = index.filter(|index| !self.silent[*index]) else {
            return true;
        };
        match entry {
            Entry::Tick(_) => {
                self.ticks[index] = Duration::MAX;
                self.nodes[index].tick(self.now);
                assert!(self.nodes[index].next_tick() > self.now);
            }
            Entry::Packet { from, packet, .. } => {
                self.nodes[index].handle(from, &packet, self.now);
            }
        }
        self.settle(index);
        true
    }

    fn run_for(&mut self, time: Duration) {
        let end = self.now + time;
        while self.step(end) {}
    }

    /// Lets a third of the nodes fall silent, but not the ones in `spare`.
    fn silence_a_third(&mut self, spare: &[usize]) {
        let mut left = self.nodes.len() / 3;
        while left > 0 {
            let index = self.random.below(self.nodes.len());
            if !self.silent[index] && !spare.contains(&index) {
                self.silent[index] = true;
                left -= 1;
            }
        }
    }

    /// Runs until a lookup of this node is over.
    fn finish(&mut self, index: usize, lookup: LookupId) -> (Vec<SocketAddrV4>, Report) {
        self.settle(index);
        let end = self.now + 5 * MINUTE;
        let mut found = Vec::new();
        loop {
            while let Some(event) = self.nodes[index].poll_event() {
                match event {
                    Event::Peers { lookup: id, peers } if id == lookup => found.extend(peers),
                    Event::Finished { lookup: id, report } if id == lookup => {
                        return (found, report);
                    }
                    other => panic!("{other:?}"),
                }
            }
            assert!(self.step(end), "the lookup does not end");
        }
    }

    fn announce(&mut self, index: usize) -> Report {
        let lookup = self.nodes[index].announce(TORRENT, port(7000), self.now);
        self.finish(index, lookup).1
    }

    fn find(&mut self, index: usize) -> (Vec<SocketAddrV4>, Report) {
        let lookup = self.nodes[index].find_peers(TORRENT, self.now);
        self.finish(index, lookup)
    }
}

/// How many nodes the networks have.
const NODES: usize = 300;

/// What an ordinary lookup may cost among so many. The limit that stops a
/// lookup in any case, `MAX_QUERIES`, is far above it.
const FEW_QUERIES: usize = 40;

#[derive(Default)]
struct Costs(Vec<usize>);

impl Costs {
    fn report(&mut self, what: &str) {
        self.0.sort_unstable();
        let sum: usize = self.0.iter().sum();
        let largest = self.0.last().copied().unwrap_or_default();
        println!(
            "{what}: {} lookups, queries for each: least {}, middle {}, mean {:.1}, most {largest}",
            self.0.len(),
            self.0[0],
            self.0[self.0.len() / 2],
            sum as f64 / self.0.len() as f64,
        );
        assert!(largest <= FEW_QUERIES && FEW_QUERIES < MAX_QUERIES);
    }
}

/// Does something for every seed, on all cores.
fn with_seeds<T: Send>(seeds: u64, each: impl Fn(u64) -> T + Sync) -> Vec<T> {
    let threads = std::thread::available_parallelism().map_or(2, |count| count.get() as u64);
    let each = &each;
    std::thread::scope(|scope| {
        let workers: Vec<_> = (0..threads)
            .map(|worker| {
                let seeds = (worker..seeds).step_by(threads as usize);
                scope.spawn(move || seeds.map(each).collect::<Vec<T>>())
            })
            .collect();
        workers
            .into_iter()
            .flat_map(|worker| worker.join().unwrap())
            .collect()
    })
}

/// One network: a peer is announced and found, first with all nodes there
/// and then with a third of them gone.
fn announce_and_find(seed: u64) -> [Vec<usize>; 2] {
    let mut world = World::new(seed, NODES);
    let (announcer, late_announcer) = (1 + seed as usize % 99, 100 + seed as usize % 100);
    let (finder, late_finder) = (200 + seed as usize % 50, 250 + seed as usize % 50);
    let peer = |index: usize| SocketAddrV4::new(*address(index).ip(), 7000);

    let announced = world.announce(announcer);
    assert_eq!(
        (announced.announced_to, announced.accepted),
        (8, 8),
        "seed {seed}"
    );
    let (found, report) = world.find(finder);
    assert_eq!(found, [peer(announcer)], "seed {seed}");
    assert_eq!(report.peers, 1);
    let all_there = vec![announced.queries, report.queries];

    // The others do not know yet that these are gone.
    world.silence_a_third(&[announcer, late_announcer, finder, late_finder]);
    let (found, report) = world.find(late_finder);
    assert_eq!(found, [peer(announcer)], "seed {seed}");
    let announced = world.announce(late_announcer);
    assert!(announced.accepted > 0, "seed {seed}");
    let (found, last) = world.find(finder);
    let found: BTreeSet<SocketAddrV4> = found.into_iter().collect();
    let expected = BTreeSet::from([peer(announcer), peer(late_announcer)]);
    assert_eq!(found, expected, "seed {seed}");
    [
        all_there,
        vec![report.queries, announced.queries, last.queries],
    ]
}

#[test]
fn a_peer_is_found_among_hundreds_of_nodes_with_every_seed() {
    const SEEDS: u64 = 100;
    let results = with_seeds(SEEDS, announce_and_find);
    assert_eq!(results.len(), SEEDS as usize);
    let (mut all_there, mut third_gone) = (Costs::default(), Costs::default());
    for [first, second] in results {
        all_there.0.extend(first);
        third_gone.0.extend(second);
    }
    all_there.report("all nodes there");
    third_gone.report("a third gone");
}

/// Announces a peer and looks for it in networks with an attacker in them,
/// each made from another seed. Gives the queries of all these lookups,
/// fewest first.
fn announce_and_find_under_attack(attacker: Attacker) -> Vec<usize> {
    const SEEDS: u64 = 40;
    let results = with_seeds(SEEDS, |seed| {
        let mut world = World::new(seed, NODES);
        world.attack(attacker);
        let (announcer, finder) = (1 + seed as usize % 99, 200 + seed as usize % 99);
        let announced = world.announce(announcer);
        let attackers = announced.closest.iter();
        let attackers = attackers.filter(|contact| Attacker::has(contact.address));
        // It takes the places two addresses can have. Else this shows nothing.
        assert_eq!(attackers.count(), 4, "seed {seed}");
        // What the attacker says about announces is of no interest.
        let keeps_it = |node: &&Node| node.stats(world.now).stored_peers == 1;
        let keepers = world.nodes.iter().filter(keeps_it).count();
        let (found, report) = world.find(finder);
        let peer = SocketAddrV4::new(*address(announcer).ip(), 7000);
        assert_eq!(found, [peer], "seed {seed}");
        (keepers, [announced.queries, report.queries])
    });
    assert_eq!(results.len(), SEEDS as usize);
    let keepers: usize = results.iter().map(|(keepers, _)| keepers).sum();
    let mut queries: Vec<usize> = results.iter().flat_map(|(_, queries)| *queries).collect();
    queries.sort_unstable();
    let keepers = keepers as f64 / SEEDS as f64;
    println!(
        "under attack: {keepers:.1} honest nodes keep a peer, queries for each lookup: \
         least {}, middle {}, most {}",
        queries[0],
        queries[queries.len() / 2],
        queries[queries.len() - 1],
    );
    assert!(keepers >= 3.5, "{keepers}");
    queries
}

#[test]
fn two_machines_that_name_each_other_do_not_shut_out_the_honest_nodes() {
    let queries = announce_and_find_under_attack(Attacker { as_named: true });
    assert!(queries[queries.len() / 2] < 30);
    assert!(queries[queries.len() - 1] <= FEW_QUERIES);
}

#[test]
fn nor_do_they_when_they_answer_under_other_ids() {
    // Nothing tells their nodes from those a stranger has slandered. They
    // cost queries, but only up to the limit and after the honest nodes.
    let queries = announce_and_find_under_attack(Attacker { as_named: false });
    assert!(queries[queries.len() - 1] <= MAX_QUERIES);
}

#[test]
fn a_lookup_finds_the_nodes_that_are_really_the_closest() {
    let mut world = World::new(7, NODES);
    let target = NodeId::from(TORRENT);
    let mut ids: Vec<NodeId> = world.nodes.iter().map(Node::id).collect();
    ids.sort_by_key(|id| id.distance(&target));
    let lookup = world.nodes[42].find_nodes(target, world.now);
    let (_, report) = world.finish(42, lookup);
    let own = world.nodes[42].id();
    let expected: Vec<NodeId> = ids.into_iter().filter(|id| *id != own).take(8).collect();
    let found: Vec<NodeId> = report.closest.iter().map(|contact| contact.id).collect();
    assert_eq!(found, expected);
}

#[test]
fn a_network_lives_on_for_hours_without_the_node_everybody_joined_by() {
    let mut world = World::new(3, 100);
    world.silent[0] = true;
    let before = world.packets;
    world.run_for(120 * MINUTE);
    let each_minute = (world.packets - before) as f64 / 120.0 / 100.0;
    println!("{each_minute:.1} packets sent by each node in a minute, with nothing to do");
    assert!(each_minute < 60.0);
    world.announce(17);
    let (found, _) = world.find(71);
    assert_eq!(found, [SocketAddrV4::new(*address(17).ip(), 7000)]);
    for node in &world.nodes[1..] {
        let stats = node.stats(world.now);
        assert!(stats.good_nodes >= 8, "{stats:?}");
    }
}

#[test]
fn nodes_with_ids_next_door_cause_no_flood_of_lookups() {
    let queries_in_an_hour = |nodes: usize, neighbours: u8| {
        let mut world = World::new(5, nodes);
        for n in 1..=neighbours {
            let mut id = *world.nodes[42].id().as_bytes();
            id[19] ^= n;
            world.join(Some(NodeId::new(id)));
        }
        world.run_for(5 * MINUTE);
        // They are really in the table, and good at first.
        let saved = world.nodes[42].saved(world.now);
        let is_neighbour = |contact: &&Contact| contact.address >= address(nodes);
        let known = saved.nodes.iter().filter(is_neighbour).count();
        assert_eq!(known, usize::from(neighbours));
        world.run_for(55 * MINUTE);
        world.nodes[42].stats(world.now).queries_sent
    };
    for nodes in [48, 100] {
        let without = queries_in_an_hour(nodes, 0);
        // From eight on they are all a lookup for the own id finds.
        for neighbours in [1, 7, 8, 12] {
            let with = queries_in_an_hour(nodes, neighbours);
            println!(
                "queries of one node of {nodes} in an hour: {without}, \
                 with {neighbours} neighbours {with}"
            );
            assert!(with < without * 2, "{with} instead of {without}");
        }
    }
}

#[test]
fn two_nodes_are_a_network() {
    let mut world = World::new(1, 2);
    for node in &world.nodes {
        assert_eq!(node.stats(world.now).good_nodes, 1);
    }
    assert_eq!(world.announce(0).accepted, 1);
    // Node 1 keeps the peer itself.
    let peer = |index: usize| SocketAddrV4::new(*address(index).ip(), 7000);
    assert_eq!(world.find(1).0, [peer(0)]);
    assert_eq!(world.announce(1).accepted, 1);
    assert_eq!(world.find(1).0, [peer(0), peer(1)]);
}
