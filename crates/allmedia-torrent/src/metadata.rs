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
//!   is memory for, and those that will be ready first, as fast as each peer
//!   has been lately, go before the others. One that has not been tried counts
//!   as the fastest. So slow peers never keep a fast one waiting.
//! - Then the right bytes are known. Everybody is named who is still there
//!   and claimed another size, and who had a false piece in the shared copy,
//!   also after it has left.
//!
//! So lies cost time, but honest peers get through as long as there is one
//! that hands out everything.
//!
//! # Limits
//!
//! - A dictionary has at most [`MAX_SIZE`](Fetch::MAX_SIZE) bytes. Who claims
//!   more is not asked for anything.
//! - Memory is taken for pieces that have arrived, never for a claim, and all
//!   copies together with what is on its way stay below
//!   [`MAX_MEMORY`](Fetch::MAX_MEMORY). If that is too little, a smaller size
//!   goes before a larger one, and of one size the copy that will be ready
//!   first before the others, which start again later. A liar can only push in
//!   front with a small size or by being fast, and is through with it the
//!   sooner.
//!   While a full copy is put together it exists twice.
//! - A peer has four requests open at a time. It is silent when nothing has
//!   come from it for 10 seconds, however many answers it owes, so a slow peer
//!   that keeps sending is not. A silent one gets one more request and twice
//!   as long, as it may have forgotten the others. After the third silence in
//!   a row it is given up, until something comes from it after all. Its copy
//!   is kept until then, unless others need the memory.
//! - It is not asked twice for the same piece while there is another. What it
//!   owes is in its queue, and the same again would only make that longer.
//! - Others are asked for a piece that was asked for 10 seconds ago, but
//!   before that for those that nobody was asked for.
//! - After a reject others are asked, and the peer is left alone for 30
//!   seconds, then for twice as long each time. The fifth in a row is the
//!   last.
//! - No peer is ever asked more than four times as often as there are
//!   pieces, plus sixteen. So a search among peers of which none has the
//!   right bytes comes to an end, and
//!   [`needs_peers`](Fetch::needs_peers) says so.
//!
//! [`Duration`]: std::time::Duration
//! [`MetadataMessage`]: crate::peer::MetadataMessage

mod assembly;
mod fetch;
mod serve;

pub use fetch::{Action, Fault, Fetch};
pub use serve::Serve;
