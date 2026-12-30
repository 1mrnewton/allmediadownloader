//! Which block to ask which peer for next, and which peers to serve.
//!
//! [`Picker`] chooses the requests of one torrent and [`Choker`] the peers
//! that get something back. Both only decide. They open no socket and no
//! file, and they read no clock: every time is a [`Duration`] since a moment
//! that the caller has chosen once, such as the start of the download. What
//! looks random in them comes from a seed. The same calls with the same
//! seed therefore give the same answers.
//!
//! [`Duration`]: std::time::Duration
//!
//! # What is asked for first
//!
//! [`Picker::next`] gives a peer blocks of 16 KiB of pieces that the peer has
//! and that are [wanted](Picker::set_files), in this order:
//!
//! 1. pieces of which other blocks were asked for already, because only a
//!    whole piece can be checked and passed on;
//! 2. while fewer than four pieces are complete, any piece, chosen by the
//!    seed: the first ones should come quickly, and rare pieces do not;
//! 3. then the piece that the fewest peers have, before it is gone. Among
//!    equals one that the peer [suggested](Picker::suggested), else the seed
//!    decides.
//!
//! In each of the three a piece of a higher [`Priority`] comes first. While a
//! peer chokes us, only the pieces count that it
//! [allows all the same](Picker::allowed_fast).
//!
//! [Sequential mode](Picker::set_sequential) replaces 2 and 3 by the order of
//! the torrent, behind the first and the last piece of every file.
//!
//! **Endgame.** When no wanted block is free any more, the ones that are
//! still on their way are asked from further peers, each from three at most.
//! The third place is not for a peer that was
//! [too late](Picker::timed_out) and has sent nothing since, so that peers
//! which never answer cannot take all three again and again. One that has not
//! had the time to show anything yet leaves that place to those that have sent
//! something, if there are any. The first one to arrive ends the other requests,
//! and [`Received::New`] names the peers to send a cancel to. Pieces that are
//! [reserved for one peer](#bad-peers) have no part in it, and do not keep it
//! from the others.
//!
//! # Sources
//!
//! A [source](Picker::join_source) is no peer but a server that has the whole
//! torrent, such as a web seed. [`Picker::next_run`] gives it many blocks in a
//! row, so that one request to the server brings them all: the best piece by
//! the order above that nobody has begun, and its neighbours as far as nobody
//! has begun them either and they have the same priority.
//!
//! Each of these pieces is [reserved](#pieces-that-are-started-over) for the
//! source. So peers and sources get in nobody's way, and a bad piece names the
//! source alone. When no piece is left that nobody has begun, a source takes
//! part in the endgame, and starts pieces over like a peer on probation.
//! What it had begun is started over by others in the same way.
//!
//! That way has its limits when nobody has sent anything yet: only one such
//! peer gets a try at each piece. So the caller has to see to it that a source
//! that sends next to nothing does not keep its pieces.
//! [`Picker::keeps_from_peer`] says whether a peer has nothing to do because of
//! it, and [`Picker::too_slow`] and [`Picker::give_back`] make its pieces free
//! for everybody.
//!
//! # Time limits
//!
//! The picker does not know how long is too long. The caller decides that and
//! says so with [`Picker::timed_out`]. Without it, a piece would wait for as
//! long as a silent peer stays connected.
//!
//! # Bad peers
//!
//! The hash of a piece says that something in it is wrong, but not what.
//!
//! - If one peer sent the whole piece, [`Failed::bad`] names it.
//! - If several did, the piece is fetched again from a single peer, and each
//!   of the senders is on probation: it is only asked for whole pieces, by
//!   itself, until it has sent as many good ones as it had a part in failed
//!   ones.
//!
//! Once a peer is named, what failed with a block from it is explained. It no
//! longer counts against the other senders, and they share pieces again.
//!
//! ## How much harm a bad peer can do
//!
//! Take a single peer among good ones whose blocks are always bad. These
//! pieces can fail because of it, and no others:
//!
//! - the first one, after which it is on probation;
//! - those in which it already had a part when that one failed: it had sent a
//!   block of them or been asked for one. Pieces that were complete and not
//!   checked yet count too. Say there are `n`;
//! - one [open piece](#pieces-that-are-started-over), because a peer on
//!   probation shares only one at a time, and none after the second failure;
//! - the first other one that it completes by itself, which names it;
//! - those that it completes by itself while that one is being checked. Say
//!   there are `m`.
//!
//! That makes at most **`3 + n + m` failed pieces**, however many good peers
//! there are, and whether they stay, choke us, leave or are slow.
//!
//! So the harm grows with the time between the last block of a piece and the
//! call of [`Picker::failed`]. If no other block of the peer arrives in that
//! time, `m` is 0. Otherwise `m` is at most what the peer sends in it, and `n`
//! grows in the same way: check a piece as soon as it is complete.
//!
//! All this holds for one connection. A peer is known by its [`PeerKey`], so
//! one that leaves and comes back with a new key starts anew and counts as one
//! more bad peer. Only the caller can prevent that: it should not let in an
//! address again that was [named](Failed::bad), and not again and again one
//! that was among the [suspects](Failed::suspects).
//!
//! With several bad peers, naming one also clears the others of the pieces
//! that they spoiled together with it, and a piece that fails later with a
//! block of the named one counts against nobody else. So another bad peer may
//! share pieces again. For that peer the count then starts anew, but only once
//! for each other bad one, because each is named only once.
//!
//! A peer that sends good pieces when it is alone, and spoils what it shares,
//! cannot be named. But after `f` failures it has to send `f` whole good
//! pieces before it may share again. In a torrent of `p` pieces it gets there
//! `√(2p)` times at most, and each time the count starts anew.
//!
//! ## Pieces that are started over
//!
//! A piece that is reserved for one peer is started over by another that has
//! nothing else left to do:
//!
//! - if the first one leaves, chokes us or does not send what it was asked
//!   for. After the third time the piece is **open**, and stays so: several
//!   peers may share it, so that a swarm of peers that come and go gets it
//!   done. Peers on probation have no part in that, apart from the single
//!   piece counted above. They may still do an open piece alone.
//! - if the first one is slow: it has had the piece for ten seconds, and will
//!   need ten more and twice as long for the rest as the other for all of it.
//!   So one slow peer does not hold up the end of a download, and the piece
//!   still comes from one peer. A peer on probation does the same with pieces
//!   that others share, because it may not add to those. It also does so if
//!   nothing has come of one for a minute.
//!
//! How fast the other one will be is only a guess, peers choke us and serve us
//! again, and new ones may join for ever. Some things keep a piece from being
//! started over again and again:
//!
//! - A peer that has not sent anything yet is expected to be slow, with 32 KiB
//!   a second, and only one such peer gets a try at each piece.
//! - An open piece is not given up as soon as nobody can go on with it, but
//!   when nothing has come of it for ten seconds. Whoever had it may be back
//!   by then.
//! - From the fourth time on that a piece is taken from a slow peer, or an
//!   open one from whoever had it, these ten seconds double each time. A peer
//!   that needs a time `t` for the piece and sends steadily can lose it only
//!   until they are more than `t / 2`, and one that chokes us now and then
//!   only until they are longer than it stays away.
//! - Whoever has lost the piece waits twice as long for it as those that have
//!   not, and once more for each peer that lost it earlier. So peers that do
//!   nothing with it cannot pass it to and fro while another one waits.
//!
//! So a download ends if one good peer has everything and stays, or chokes us
//! or leaves and comes back again and again, also if that is never for long
//! enough to send a whole piece. With many bad peers it can take long, because
//! each may have the piece for that time before the good one does.
//!
//! The blocks that had come are then asked for again, also those that
//! [`Picker::received`] had called new. The requests that are still open at a
//! slow peer are closed, and [`Picker::to_cancel`] names them.
//!
//! # What it costs
//!
//! The pieces are kept in order, so `next` looks at the best ones only. A
//! peer passes over those it does not have, and remembers how far it has
//! come: a piece is passed over once and not again in the next call. When a
//! piece moves in the order, that is one step more for each peer that is asked
//! after it, and none for the others. Only when a peer finds nothing else, all
//! pieces are looked at that are on their way.
//!
//! How many peers are connected makes no difference to a call, whether they
//! are silent, choke us or have nothing we want. What each of them has and may
//! be asked for is kept piece by piece as well, one bit for a peer. So whether
//! somebody else could send a piece is one step for every 512 peers. When a
//! peer may be asked again for a piece it did not send in time, that is a step
//! of its own, once.
//!
//! All pieces are gone through when a peer with many of them joins or leaves,
//! when files are chosen, when the mode changes and when the fourth piece is
//! complete. [`Picker::steps`] counts what the calls of `next` have cost, and
//! [`Picker::looked_at`] the pieces alone.
//!
//! # Whom to serve
//!
//! [`Choker::round`] is due every 10 seconds and returns what changes.
//!
//! - While downloading, the slots go to the interested peers that sent us
//!   most in the last 20 seconds.
//! - While seeding they go to those that took most, except for one, which
//!   goes to the peer that has waited longest, for 30 seconds.
//! - Beside the slots one peer is served on trial ("optimistic unchoke"),
//!   another one every 30 seconds. One that was never served is three times
//!   as likely to be drawn. It is how peers get to show what they can send,
//!   and how we get to know them.
//! - A peer that left our requests open for 60 seconds without sending a
//!   block is snubbed: it gets no slot, only the trial.
//!
//! # Together with a connection
//!
//! [`Connection`](crate::peer::Connection) knows what may be said, and these
//! two decide what is said. Every [`Event`](crate::peer::Event) of a
//! connection has its method here, and what comes out goes through
//! [`Connection::send`](crate::peer::Connection::send) before it is written.
//!
//! When a peer is choked, the choke is sent first, and then a reject for each
//! block in [`Connection::to_reject`](crate::peer::Connection::to_reject).
//!
//! What happens at one peer can change what there is to ask of all others: a
//! block becomes free when its peer leaves, takes too long or spoils a piece,
//! and a peer runs dry when its last request is cancelled because the block
//! came from elsewhere. Nothing more may ever come from a peer without
//! requests, so it is not enough to ask a peer when it has sent something.
//! **Ask every peer** after such a change, and once a second in any case,
//! because some of the rules above go by time. The same step tells the choker
//! that a peer owes us nothing, or it would soon count as snubbed, and tells
//! the peer when we are no longer interested.
//!
//! ```
//! use std::collections::BTreeMap;
//! use std::time::Duration;
//!
//! use allmedia_torrent::peer::{Block, Connection, Event, Message, Violation};
//! use allmedia_torrent::picker::{Choker, Picker, PeerKey, Received};
//!
//! struct Swarm {
//!     picker: Picker,
//!     choker: Choker,
//!     connections: BTreeMap<PeerKey, Connection>,
//!     /// What is to be written to the sockets.
//!     outbox: Vec<(PeerKey, Vec<u8>)>,
//! }
//!
//! impl Swarm {
//!     /// After the handshakes.
//!     fn join(&mut self, peer: PeerKey, connection: Connection, now: Duration) {
//!         if let Some(pieces) = connection.peer_pieces() {
//!             self.picker.join(peer, pieces.clone());
//!         }
//!         self.choker.join(peer, now);
//!         self.connections.insert(peer, connection);
//!     }
//!
//!     fn send(&mut self, peer: PeerKey, message: &Message<'_>) -> Result<(), Violation> {
//!         let Some(connection) = self.connections.get_mut(&peer) else {
//!             return Ok(());
//!         };
//!         connection.send(message)?;
//!         let mut bytes = Vec::new();
//!         message.encode_into(&mut bytes);
//!         self.outbox.push((peer, bytes));
//!         Ok(())
//!     }
//!
//!     /// For every event of a connection.
//!     fn event(&mut self, peer: PeerKey, event: Event<'_>, now: Duration) -> Result<(), Violation> {
//!         match event {
//!             Event::Pieces => {
//!                 let connection = self.connections.get(&peer);
//!                 if let Some(pieces) = connection.and_then(|c| c.peer_pieces()) {
//!                     self.picker.set_pieces(peer, pieces.clone());
//!                 }
//!             }
//!             Event::Have(piece) => self.picker.have(peer, piece),
//!             Event::Choked { dropped } => self.picker.choked(peer, &dropped),
//!             Event::Unchoked => self.picker.unchoked(peer),
//!             Event::AllowedFast(piece) => self.picker.allowed_fast(peer, piece),
//!             Event::Suggested(piece) => self.picker.suggested(peer, piece),
//!             Event::Rejected(block) => self.picker.rejected(peer, block, now),
//!             Event::Interested => self.choker.interested(peer, true),
//!             Event::NotInterested => self.choker.interested(peer, false),
//!             Event::ExtendedHandshake(handshake) => {
//!                 if let Some(requests) = handshake.request_queue {
//!                     self.picker.set_queue_limit(peer, requests);
//!                 }
//!             }
//!             Event::Block { block, data } => {
//!                 self.choker.received(peer, block.length, now);
//!                 if let Received::New { complete, cancel } = self.picker.received(peer, block, now) {
//!                     for other in cancel {
//!                         self.send(other, &Message::Cancel(block))?;
//!                         self.ask(other, now)?;
//!                     }
//!                     // Write `data`. If the piece is `complete`, check its
//!                     // hash and call `checked`.
//!                     # let _ = data;
//!                     # if complete { self.checked(block.index, true, now)?; }
//!                 }
//!             }
//!             _ => {}
//!         }
//!         self.ask(peer, now)
//!     }
//!
//!     /// The hash of a piece is right or wrong.
//!     fn checked(&mut self, piece: u32, good: bool, now: Duration) -> Result<(), Violation> {
//!         if good {
//!             for (peer, block) in self.picker.verified(piece) {
//!                 self.send(peer, &Message::Cancel(block))?;
//!             }
//!             for peer in self.peers() {
//!                 self.send(peer, &Message::Have(piece))?;
//!             }
//!         } else if let Some(bad) = self.picker.failed(piece).bad {
//!             return self.leave(bad, now);
//!         }
//!         self.ask_all(now)
//!     }
//!
//!     /// The connection has ended, or is to end.
//!     fn leave(&mut self, peer: PeerKey, now: Duration) -> Result<(), Violation> {
//!         self.picker.leave(peer);
//!         self.choker.leave(peer);
//!         self.connections.remove(&peer);
//!         self.ask_all(now)
//!     }
//!
//!     /// Once a second.
//!     fn tick(&mut self, now: Duration) -> Result<(), Violation> {
//!         // First call `timed_out` for each request that is open for too long,
//!         // and send a cancel for it.
//!         self.ask_all(now)?;
//!         self.round(now)
//!     }
//!
//!     fn peers(&self) -> Vec<PeerKey> {
//!         self.connections.keys().copied().collect()
//!     }
//!
//!     fn ask_all(&mut self, now: Duration) -> Result<(), Violation> {
//!         for peer in self.peers() {
//!             self.ask(peer, now)?;
//!         }
//!         Ok(())
//!     }
//!
//!     /// Says whether we want something, and keeps enough requests open.
//!     fn ask(&mut self, peer: PeerKey, now: Duration) -> Result<(), Violation> {
//!         let interesting = self.picker.is_interesting(peer);
//!         let told = self.connections.get(&peer).map(|c| c.is_interested());
//!         if told.is_some_and(|told| told != interesting) {
//!             let message = if interesting { Message::Interested } else { Message::NotInterested };
//!             self.send(peer, &message)?;
//!         }
//!         let wanted = self.picker.wanted_requests(peer, now);
//!         let room = wanted.saturating_sub(self.picker.requested(peer).len());
//!         for block in self.picker.next(peer, room, now) {
//!             self.send(peer, &Message::Request(block))?;
//!         }
//!         self.count(peer, now);
//!         // Requests at slow peers, for what this one is asked for now.
//!         for (slow, block) in self.picker.to_cancel() {
//!             self.send(slow, &Message::Cancel(block))?;
//!             self.count(slow, now);
//!         }
//!         Ok(())
//!     }
//!
//!     /// Tells the choker whether the peer owes us a block.
//!     fn count(&mut self, peer: PeerKey, now: Duration) {
//!         let asking = self.picker.requested(peer).len() > 0;
//!         self.choker.asking(peer, asking, now);
//!     }
//!
//!     /// Changes something every ten seconds only.
//!     fn round(&mut self, now: Duration) -> Result<(), Violation> {
//!         let changes = self.choker.round(now);
//!         for peer in changes.choke {
//!             self.send(peer, &Message::Choke)?;
//!             let open: Vec<Block> = match self.connections.get(&peer) {
//!                 Some(connection) => connection.to_reject().collect(),
//!                 None => Vec::new(),
//!             };
//!             for block in open {
//!                 self.send(peer, &Message::Reject(block))?;
//!             }
//!         }
//!         for peer in changes.unchoke {
//!             self.send(peer, &Message::Unchoke)?;
//!         }
//!         Ok(())
//!     }
//! }
//! #
//! # use allmedia_torrent::{Info, bencode::Item, peer::{Bitfield, Reserved}};
//! # let info = Item::dict([
//! #     ("length", Item::from(20_000)),
//! #     ("name", Item::from("file")),
//! #     ("piece length", Item::from(32_768)),
//! #     ("pieces", Item::from(vec![0; 20])),
//! # ]);
//! # let info = Info::from_bytes(&info.encode())?;
//! # let (fast, now) = (Reserved::NONE.with_fast(), Duration::ZERO);
//! # let mut swarm = Swarm {
//! #     picker: Picker::new(&info, &Bitfield::none(1), 7)?,
//! #     choker: Choker::new(7),
//! #     connections: BTreeMap::new(),
//! #     outbox: Vec::new(),
//! # };
//! # let (one, two) = (PeerKey(1), PeerKey(2));
//! # let (first, second) = (vec![1; 16_384], vec![1; 3_616]);
//! # for peer in [one, two] {
//! #     swarm.join(peer, Connection::new(fast, fast, Some(1)), now);
//! # }
//! # // Both are asked for both blocks, and the first one sends them.
//! # for (peer, message) in [
//! #     (one, Message::HaveAll),
//! #     (one, Message::Interested),
//! #     (one, Message::Unchoke),
//! #     (two, Message::HaveAll),
//! #     (two, Message::Unchoke),
//! #     (one, Message::Piece { index: 0, begin: 0, data: &first }),
//! #     (one, Message::Piece { index: 0, begin: 16_384, data: &second }),
//! # ] {
//! #     let event = swarm.connections.get_mut(&peer).map(|c| c.receive(message));
//! #     swarm.event(peer, event.unwrap_or(Ok(Event::Nothing))?, now)?;
//! # }
//! # swarm.tick(now)?;
//! # assert!(swarm.picker.is_complete());
//! # let sent = |to| -> Vec<u8> {
//! #     let messages = swarm.outbox.iter().filter(|(peer, _)| *peer == to);
//! #     messages.map(|(_, bytes)| bytes[4]).collect()
//! # };
//! # // Interested, two requests, have, not interested, unchoke.
//! # assert_eq!(sent(one), [2, 6, 6, 4, 3, 1]);
//! # // The other one gets two cancels, and hears that we are done.
//! # assert_eq!(sent(two), [2, 6, 6, 8, 8, 4, 3]);
//! # // It is not taken for one that owes us something.
//! # assert!(!swarm.choker.is_snubbed(two, Duration::from_secs(100)));
//! # swarm.leave(two, now)?;
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```

mod begun;
mod choker;
mod doubt;
mod order;
mod pieces;
mod random;
pub(crate) mod rate;
mod reach;
mod selection;

use std::fmt;

pub use choker::{Changes, Choker};
pub use pieces::{Failed, Picker, PickerError, Received};
pub use selection::Priority;

/// Names one connection to a peer, for [`Picker`] and [`Choker`] alike.
///
/// The caller hands out the numbers. A number is never used for a second
/// connection, not even after the first has ended: the picker remembers who
/// sent the blocks of a piece until the piece has been checked.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PeerKey(pub u64);

impl fmt::Display for PeerKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "peer {}", self.0)
    }
}
