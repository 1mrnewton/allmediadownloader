//! What it costs to choose a block among many peers that are connected and
//! send nothing. It is counted in steps, so that no test depends on how fast
//! the machine is.

use std::ops::Range;
use std::time::{Duration, Instant};

use allmedia_torrent::Info;
use allmedia_torrent::bencode::Item;
use allmedia_torrent::peer::{BLOCK_SIZE, Bitfield, Block};
use allmedia_torrent::picker::{PeerKey, Picker, Received};

const NOW: Duration = Duration::from_secs(100);

/// We have these pieces from the start.
const OURS: Range<u32> = 0..8;

/// The peers that matter have the highest keys. Whoever goes through all of
/// them in order comes to these last.
const LOADERS: [PeerKey; 2] = [PeerKey(100_000), PeerKey(100_001)];
const HELPER: PeerKey = PeerKey(100_002);
const ASKER: PeerKey = PeerKey(100_003);

/// A torrent of `pieces` pieces of two blocks each.
fn torrent(pieces: u32) -> Info {
    let piece = i64::from(2 * BLOCK_SIZE);
    let info = Item::dict([
        ("length", Item::from(i64::from(pieces) * piece)),
        ("name", Item::from("test")),
        ("piece length", Item::from(piece)),
        ("pieces", Item::from(vec![0; pieces as usize * 20])),
    ]);
    Info::from_bytes(&info.encode()).expect("a torrent")
}

/// What the peers are like that send nothing.
#[derive(Debug, Clone, Copy)]
enum Silent {
    /// They have never let us ask for anything.
    Choking,
    /// They choke us now, after they have sent something.
    Gone,
    /// They choke us, except for one piece that others have begun.
    Allowing,
    /// They serve us and have sent something, but have only what we have.
    Useless,
    /// They serve us, and nobody has asked them for anything yet.
    Untried,
    /// They serve us, and have let a request run out.
    Late,
}

const SILENT: [Silent; 6] = [
    Silent::Choking,
    Silent::Gone,
    Silent::Allowing,
    Silent::Useless,
    Silent::Untried,
    Silent::Late,
];

/// Who is asked, and what there is to ask for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Pick {
    /// Most pieces are untouched. The peer sends each block it is asked for.
    Free,
    /// Every block is asked from two peers already. The peer has not sent
    /// anything yet, so the last place is not for it.
    LateGuest,
    /// The same, but the peer has sent something, and gets the last places.
    Endgame,
    /// The peer is on probation, and there is nothing left but pieces that
    /// others have begun and somebody else could go on with.
    Probation,
}

const PICKS: [Pick; 4] = [Pick::Free, Pick::LateGuest, Pick::Endgame, Pick::Probation];

struct Swarm {
    picker: Picker,
    pieces: u32,
}

impl Swarm {
    /// A torrent with `count` silent peers in which `ASKER` is the next to be
    /// asked, under the conditions of `pick`.
    fn new(pieces: u32, count: u64, silent: Silent, pick: Pick) -> Self {
        let have = some(pieces, OURS);
        let picker = Picker::new(&torrent(pieces), &have, 1).expect("a picker");
        let mut swarm = Self { picker, pieces };
        swarm.join(HELPER);
        swarm.join(ASKER);
        if pick == Pick::Probation {
            swarm.put_on_probation();
        }
        for peer in (0..count).map(PeerKey) {
            swarm.join_silent(peer, silent);
        }
        let everything = 2 * pieces as usize;
        match pick {
            Pick::Free => {}
            Pick::LateGuest | Pick::Endgame => {
                swarm.fetch_one(HELPER);
                if pick == Pick::Endgame {
                    swarm.fetch_one(ASKER);
                }
                for loader in LOADERS {
                    swarm.join(loader);
                    swarm.picker.next(loader, everything, NOW);
                }
                assert!(swarm.picker.is_endgame());
            }
            Pick::Probation => {
                // Half of each piece is here, and nobody is asked for the
                // rest.
                for block in swarm.picker.next(HELPER, everything, NOW) {
                    if block.begin == 0 {
                        swarm.receive(HELPER, block);
                    }
                }
                let open: Vec<Block> = swarm.picker.requested(HELPER).collect();
                swarm.picker.choked(HELPER, &open);
                swarm.picker.unchoked(HELPER);
            }
        }
        swarm
    }

    fn join(&mut self, peer: PeerKey) {
        self.picker.join(peer, Bitfield::all(self.pieces));
        self.picker.unchoked(peer);
    }

    fn join_silent(&mut self, peer: PeerKey, silent: Silent) {
        let ours = Block {
            index: 0,
            begin: 0,
            length: BLOCK_SIZE,
        };
        match silent {
            Silent::Choking => self.picker.join(peer, Bitfield::all(self.pieces)),
            Silent::Gone => {
                self.join(peer);
                self.receive(peer, ours);
                self.picker.choked(peer, &[]);
            }
            Silent::Allowing => {
                self.picker.join(peer, Bitfield::all(self.pieces));
                self.receive(peer, ours);
                self.picker.allowed_fast(peer, self.pieces - 1);
            }
            Silent::Useless => {
                self.picker.join(peer, some(self.pieces, OURS));
                self.picker.unchoked(peer);
                self.receive(peer, ours);
            }
            Silent::Untried => self.join(peer),
            Silent::Late => {
                self.join(peer);
                for block in self.picker.next(peer, 1, NOW) {
                    assert!(self.picker.timed_out(peer, block, NOW));
                }
            }
        }
    }

    fn receive(&mut self, peer: PeerKey, block: Block) {
        let received = self.picker.received(peer, block, NOW);
        if let Received::New { complete: true, .. } = received {
            self.picker.verified(block.index);
        }
    }

    /// Gets a whole piece from the peer.
    fn fetch_one(&mut self, peer: PeerKey) {
        for block in self.picker.next(peer, 2, NOW) {
            self.receive(peer, block);
        }
    }

    /// Lets a piece fail that `ASKER` has sent together with another peer.
    fn put_on_probation(&mut self) {
        let [other, _] = LOADERS;
        self.join(other);
        let blocks = [ASKER, other].map(|peer| (peer, self.picker.next(peer, 1, NOW)[0]));
        for (peer, block) in blocks {
            self.picker.received(peer, block, NOW);
        }
        let failed = self.picker.failed(blocks[0].1.index);
        assert_eq!(failed.suspects, [other, ASKER]);
        self.picker.leave(other);
    }

    /// Asks `ASKER` for a block, and gives what it has cost.
    fn pick(&mut self, pick: Pick) -> u64 {
        let before = self.picker.steps();
        let blocks = self.picker.next(ASKER, 1, NOW);
        let steps = self.picker.steps() - before;
        assert_eq!(blocks.len(), usize::from(pick.has_some()), "{pick:?}");
        if pick == Pick::Free {
            self.receive(ASKER, blocks[0]);
        }
        steps
    }
}

impl Pick {
    /// True if there is a block for the peer.
    fn has_some(self) -> bool {
        matches!(self, Self::Free | Self::Endgame)
    }
}

/// These pieces, of so many.
fn some(count: u32, pieces: Range<u32>) -> Bitfield {
    let mut field = Bitfield::none(count);
    for index in pieces {
        field.set(index);
    }
    field
}

#[test]
fn a_block_costs_the_same_with_5_and_with_500_silent_peers() {
    const PIECES: u32 = 300;
    for pick in PICKS {
        for silent in SILENT {
            let [few, many] = [5, 500].map(|count| {
                let mut swarm = Swarm::new(PIECES, count, silent, pick);
                [(); 30].map(|()| swarm.pick(pick))
            });
            let most = few.iter().max();
            println!(
                "{pick:?}, {silent:?}: at most {most:?}, {:?}",
                many.iter().max()
            );
            for (few, many) in few.iter().zip(&many) {
                assert!(*many <= 2 * few, "{pick:?}, {silent:?}: {many}, {few}");
            }
            // Each piece is looked at, and may be looked at again as one that
            // could be started over. Once it is compared with the peers.
            assert!(
                most <= Some(&(3 * u64::from(PIECES))),
                "{pick:?}, {silent:?}"
            );
        }
    }
}

#[test]
fn the_silent_peers_cost_no_more_when_it_is_their_turn() {
    let cost = |count: u64| {
        let mut swarm = Swarm::new(300, count, Silent::Untried, Pick::LateGuest);
        let before = swarm.picker.steps();
        for peer in (0..count).map(PeerKey) {
            assert!(swarm.picker.next(peer, 4, NOW).is_empty());
        }
        (swarm.picker.steps() - before) / count
    };
    let (few, many) = (cost(5), cost(500));
    assert!(many <= 2 * few, "{many}, {few}");
}

#[test]
fn a_request_that_ran_out_costs_one_step_later() {
    for pick in [Pick::LateGuest, Pick::Probation] {
        let mut swarm = Swarm::new(300, 500, Silent::Late, pick);
        let usual = swarm.pick(pick);
        // From then on they can be asked for the same pieces again.
        let later = NOW + Duration::from_secs(30);
        let mut cost = || {
            let before = swarm.picker.steps();
            swarm.picker.next(ASKER, 1, later);
            swarm.picker.steps() - before
        };
        assert!(cost() <= usual + 500, "{pick:?}");
        assert!(cost() <= usual, "{pick:?}");
    }
}

/// With 20,000 pieces, only two kinds of silent peers: it takes long to get
/// there.
#[test]
#[ignore = "prints what it costs and checks nothing, and takes minutes"]
fn print_the_costs() {
    for (pieces, silent) in [
        (2_000, &SILENT[..]),
        (20_000, &[Silent::Gone, Silent::Late]),
    ] {
        for (pick, silent) in PICKS
            .iter()
            .flat_map(|pick| silent.iter().map(move |silent| (*pick, *silent)))
        {
            let costs = [5, 50, 200, 500].map(|count| {
                let mut swarm = Swarm::new(pieces, count, silent, pick);
                let (start, mut steps, mut picks) = (Instant::now(), 0, 0_u32);
                while picks < 200 && (picks < 3 || start.elapsed().as_millis() < 300) {
                    steps += swarm.pick(pick);
                    picks += 1;
                }
                let time = start.elapsed().as_secs_f64() * 1e6 / f64::from(picks);
                format!("{:>6} {time:>7.1} us", steps / u64::from(picks))
            });
            let who = format!("{pick:?}, {silent:?}");
            println!("{pieces:>6} {who:<21} {}", costs.join(" |"));
        }
    }
}
