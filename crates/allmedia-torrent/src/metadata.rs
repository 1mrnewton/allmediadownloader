//! A magnet link's details from peers (BEP 9): asking for the `info`
//! dictionary, putting it together and giving it out.
//!
//! [`Fetch`] gets the dictionary of one torrent, of which only the hash is
//! known, and [`Serve`] hands it to others. Both only decide what is said.
//! The messages are [`MetadataMessage`]s, the caller carries them, and times
//! are given as a [`Duration`] since a moment that the caller has chosen
//! once. Nothing here is random: the same calls give the same answers.
//!
//! ```
//! use std::time::Duration;
//!
//! use allmedia_torrent::metadata::{Action, Fetch, Serve};
//! use allmedia_torrent::peer::MetadataMessage;
//! use allmedia_torrent::{InfoHash, Magnet, Metainfo};
//!
//! let raw = b"d6:lengthi5e4:name5:a.txt12:piece lengthi16384e6:pieces20:01234567890123456789e";
//! let magnet = Magnet::new(InfoHash::of(raw)).with_tracker("udp://t.example:6969");
//!
//! // The peer with the number 7 has the details, and said how long they are.
//! let mut other = Serve::new(raw);
//! let now = Duration::ZERO;
//! let mut fetch = Fetch::new(magnet.info_hash());
//! fetch.arrived(7, raw.len() as u32);
//!
//! let mut torrent = None;
//! while let Some(action) = fetch.poll(now) {
//!     match action {
//!         Action::Ask { peer, piece } => {
//!             // MetadataMessage::Request { piece } goes out, and this comes back:
//!             match other.answer("us", piece) {
//!                 MetadataMessage::Data { piece, total_size, data } => {
//!                     fetch.piece(peer, piece, total_size, data, now);
//!                 }
//!                 _ => fetch.rejected(peer, piece, now),
//!             }
//!         }
//!         Action::Fault { peer, fault } => println!("{peer}: {fault}"),
//!         Action::Done(info) => torrent = Metainfo::from_magnet(*info, &magnet),
//!         Action::Unusable(error) => println!("no torrent we can use: {error}"),
//!     }
//! }
//! assert_eq!(torrent.expect("the peer was honest").info().name(), "a.txt");
//! ```
//!
//! # Use
//!
//! Tell a [`Fetch`] what happens, with [`arrived`](Fetch::arrived),
//! [`piece`](Fetch::piece), [`rejected`](Fetch::rejected) and
//! [`left`](Fetch::left). Right after that, and when the time in
//! [`deadline`](Fetch::deadline) has come, call [`poll`](Fetch::poll) until it
//! returns `None`.
//!
//! # Whom to believe
//!
//! Only the hash of the whole dictionary can be checked, so a peer may lie
//! about its length and about every piece, and a wrong hash does not say who
//! did.
//!
//! - Peers that claim **different sizes** are kept apart, and never add to
//!   the same copy.
//! - Peers that claim **one size** share the work at first. If the hash is
//!   wrong and one peer sent everything, that peer is named. If several did,
//!   each peer of that size fills a copy of its own from then on, starting
//!   with what it has sent already. A copy that is wrong names its peer; one
//!   that is right ends the search. Only as many are filled at a time as there
//!   is memory for. One of them is the one whose turn it is, see below. The
//!   others are those that will be ready first, as fast as each peer has been
//!   lately, with the time that it had to rest after a reject. One that has
//!   not been tried counts as the fastest. So a fast peer seldom waits for slow
//!   ones; it can happen when it paused right at its start, and then until one
//!   of them is ready or it has its turn.
//! - While they share, the first answer for a piece counts. What another peer
//!   sends for it later is kept beside the shared copy as long as there is
//!   memory that nobody else wants. It fills the gap if the first one is named,
//!   and is part of the peer's own copy if all go on alone. So an honest peer
//!   is not asked for the same again because a liar was faster.
//! - Then the right bytes are known. Everybody is named who is still there
//!   and claimed another size, and who had a false piece in the shared copy,
//!   also after it has left.
//!
//! So lies cost time, but honest peers get through as long as there is one
//! that hands out everything.
//!
//! # Turns
//!
//! When memory is short, one copy is thrown away for another, and liars could
//! see to it that it is always that of the honest peer. So there is one copy
//! at a time that is sure of its memory. The turn goes round among the copies,
//! the shared ones of each size and those of single peers, in the order in
//! which they came. Who has had it is the last again.
//!
//! - A turn ends when the copy is complete, when nobody who adds to it can be
//!   asked any more, or when nothing was added to it for 90 seconds while
//!   others wait for theirs. A piece that a peer sends for its own copy again
//!   counts as added too, but only as often in a turn as a peer may owe
//!   answers: a slow one may have been asked for so many before its turn, and
//!   sends them first.
//! - An honest peer that answers in order and fills its own copy needs one
//!   turn if it always sends the next piece in less than 70 seconds. A shared
//!   copy needs one if there is a peer that is never silent for 10 seconds.
//!   Peers that are slower than that get through when there is memory for all
//!   the copies.
//! - What a peer is asked for outside its turns can be in vain, so that is
//!   counted apart and never takes from what it can be asked for in them.
//!
//! That bounds the search once such an honest peer is there: say `p` other
//! peers come before it is through, none of which claims more than `n` pieces.
//! Before the honest peer has its turn, each of them has at most one while the
//! right size still shares a copy and one more after that, and can make the
//! shared copy start again once, by which it is named. So the dictionary is
//! here after at most `3p + 2` times filling a copy, each of which takes at
//! most `90 (n + 9)` seconds. It only takes that long if liars hold all the
//! memory all the time and send a piece every 90 seconds. Who comes later gets
//! in line behind the honest peer.
//!
//! # Limits
//!
//! - A dictionary has at most [`MAX_SIZE`](Fetch::MAX_SIZE) bytes. Who claims
//!   more is not asked for anything.
//! - Memory is taken for pieces that have arrived, never for a claim, and all
//!   copies together with what is on its way stay below
//!   [`MAX_MEMORY`](Fetch::MAX_MEMORY). If that is too little, the copy whose
//!   turn it is goes first, then a smaller size before a larger one, and of one
//!   size the copy that will be ready first before the others, which start
//!   again later. While a full copy is put together it exists twice.
//! - A peer has four requests open at a time. It is silent when nothing has
//!   come from it for 10 seconds, however many answers it owes, so a slow peer
//!   that keeps sending is not. A silent one gets one more request and twice
//!   as long, as it may have forgotten the others. It never owes more than
//!   eight answers, and never more than one above the number of pieces: from
//!   then on it only gets the time. So a slow peer that is asked for the last
//!   pieces again and again is not used up by that, however small the
//!   dictionary. After the third silence in a row it is given up, until
//!   something comes from it after all. Its copy is kept until then, unless
//!   others need the memory.
//! - It is not asked twice for the same piece while there is another. What it
//!   owes is in its queue, and the same again would only make that longer.
//! - Others are asked for a piece that was asked for 10 seconds ago, but
//!   before that for those that nobody was asked for. Two may be asked for the
//!   same at a time, and all if the turn of the shared copy passes with nothing.
//! - After a reject others are asked, and the peer is left alone for 30
//!   seconds, then for twice as long each time. The fifth in a row is the
//!   last.
//! - A peer whose size has `n` pieces is asked at most `2n` times outside of
//!   its turns, or 16 times if that is more, and `4n + 16` times in them. The
//!   count of those in turns starts again when the shared copy turned out to be
//!   wrong: once for each peer of its size that is named while they share it,
//!   and once when all go on alone. A peer that has used up both is given up,
//!   and nobody is for less while it hands out what it is asked for. So a
//!   search among peers of which none has the right bytes comes to an end, and
//!   [`needs_peers`](Fetch::needs_peers) says so.
//!
//! [`Duration`]: std::time::Duration
//! [`MetadataMessage`]: crate::peer::MetadataMessage

mod assembly;
mod fetch;
mod serve;

pub use fetch::{Action, Fault, Fetch};
pub use serve::Serve;
