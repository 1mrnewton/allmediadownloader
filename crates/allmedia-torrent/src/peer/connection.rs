//! What both sides of a connection have said so far, and whether the next
//! message may follow it.

use std::collections::{BTreeSet, VecDeque};
use std::{fmt, mem};

use super::message::id;
use super::{
    BLOCK_SIZE, Bitfield, BitfieldError, Block, Decoder, ExtendedHandshake, ExtensionError,
    Extensions, Message, Reserved,
};

/// How many of our requests that no longer count (taken back, or dropped by
/// a choke) are remembered, because their blocks may still be on the way.
const LATE_LIMIT: usize = 1024;

/// How many `have` messages are remembered while the number of pieces is not
/// known.
const EARLY_HAVES_LIMIT: usize = 4096;

/// How many pieces are remembered that a peer lets us download while it
/// chokes us. Clients offer about ten.
const ALLOWED_FAST_LIMIT: usize = 128;

/// The state of one connection after the handshakes: a record of what was
/// said, without sockets, clocks or decisions.
///
/// Every message goes through it, in the order it is received or sent:
///
/// - [`receive`](Self::receive) takes a message from the peer and returns
///   the [`Event`] it amounts to, or the [`Violation`] for which the
///   connection should be closed;
/// - [`send`](Self::send) takes a message **before** it is written to the
///   peer. It refuses, with nothing changed, what the protocol does not
///   allow at this point.
///
/// In between it answers the questions the piece picker and the uploader
/// have: who chokes whom, what the peer has, which requests are open on
/// both sides.
///
/// ```
/// use allmedia_torrent::peer::{Block, Connection, Event, Message, Reserved};
///
/// // Neither side offered an extension; the torrent has two pieces.
/// let mut connection = Connection::new(Reserved::NONE, Reserved::NONE, Some(2));
///
/// assert_eq!(connection.receive(Message::Bitfield(&[0b1000_0000])), Ok(Event::Pieces));
/// connection.send(&Message::Interested)?;
/// assert_eq!(connection.receive(Message::Unchoke), Ok(Event::Unchoked));
///
/// let block = Block { index: 0, begin: 0, length: 3 };
/// connection.send(&Message::Request(block))?;
/// assert_eq!(connection.requested(), [block]);
///
/// let answer = Message::Piece { index: 0, begin: 0, data: b"abc" };
/// assert_eq!(connection.receive(answer), Ok(Event::Block { block, data: b"abc" }));
/// // Nobody asked for it a second time.
/// assert!(connection.receive(answer).is_err());
/// # Ok::<(), allmedia_torrent::peer::Violation>(())
/// ```
///
/// # The fast extension
///
/// It is in use if both sides offered it, and changes what a choke means.
/// Without it a choke silently drops every open request, so
/// [`Event::Choked`] hands ours back to be asked for elsewhere. With it
/// every request gets exactly one answer, a block or a reject, whether the
/// sender is choked or not, and stays open until then.
///
/// # Before the number of pieces is known
///
/// A download from a magnet link starts without it. What the peer says about
/// its pieces is then kept as it came and checked in
/// [`set_pieces`](Self::set_pieces).
///
/// # Memory
///
/// Everything a peer can make this type remember has a limit, so a
/// connection takes a bitfield and some tens of kilobytes at most.
#[derive(Debug, Clone)]
pub struct Connection {
    fast: bool,
    extension_protocol: bool,
    us: Side,
    peer: Side,
    peer_pieces: Pieces,
    /// Our requests that wait for an answer, oldest first.
    requested: Vec<Block>,
    /// Without the fast extension: requests of ours that a choke dropped or
    /// that we took back. The peer may have answered before it knew.
    late: VecDeque<Block>,
    /// The peer's requests that wait for our answer, oldest first.
    peer_requested: Vec<Block>,
    /// Pieces the peer gives us even while it chokes us.
    allowed_to_us: BTreeSet<u32>,
    /// Pieces we give the peer even while we choke it.
    allowed_to_peer: BTreeSet<u32>,
    peer_extensions: Extensions,
}

/// What one side has said about itself.
#[derive(Debug, Clone, Copy)]
struct Side {
    choking: bool,
    interested: bool,
    /// It has sent a message that a bitfield may not follow.
    started: bool,
}

impl Side {
    /// How every connection starts.
    const NEW: Self = Self {
        choking: true,
        interested: false,
        started: false,
    };

    /// Checks that a message about all pieces may still come.
    fn check_first(&self, id: u8) -> Result<(), Violation> {
        if self.started {
            return Err(Violation::NotFirst { id });
        }
        Ok(())
    }

    /// Takes note that `message` was sent. Extended handshakes and DHT ports
    /// go out as soon as the handshake is done, by many clients before the
    /// bitfield, so they do not count.
    fn note(&mut self, message: &Message<'_>) {
        self.started |= !matches!(
            message,
            Message::KeepAlive
                | Message::Port(_)
                | Message::Extended { .. }
                | Message::Unknown { .. }
        );
    }
}

/// What the peer has.
#[derive(Debug, Clone)]
enum Pieces {
    Known(Bitfield),
    /// We do not know yet how many pieces there are.
    Unknown {
        first: First,
        haves: BTreeSet<u32>,
    },
}

/// What the peer opened with while we could not make sense of it.
#[derive(Debug, Clone)]
enum First {
    Nothing,
    All,
    Bits(Vec<u8>),
}

impl Connection {
    /// The longest block a peer may ask us for: 128 KiB.
    ///
    /// The protocol's text knows only 16 KiB and says that others close the
    /// connection on more. But clients that ask for 32 to 128 KiB have long
    /// been around and most others serve them, so turning them away would
    /// only cost us peers. The limit keeps a single request from tying up
    /// much memory.
    pub const MAX_PEER_REQUEST: u32 = 128 * 1024;

    /// How many requests of a peer may be open at a time. The number to name
    /// as `reqq` in the extended handshake should be well below, as not
    /// every client heeds it.
    pub const MAX_PEER_REQUESTS: usize = 1024;

    /// The state right after the handshakes: both sides choke, neither is
    /// interested, and the peer has no pieces.
    ///
    /// `ours` and `theirs` are the reserved bytes of the two handshakes and
    /// `pieces` is how many pieces the torrent has, if that is known.
    pub fn new(ours: Reserved, theirs: Reserved, pieces: Option<u32>) -> Self {
        let shared = ours.shared_with(theirs);
        Self {
            fast: shared.has_fast(),
            extension_protocol: shared.has_extension_protocol(),
            us: Side::NEW,
            peer: Side::NEW,
            peer_pieces: match pieces {
                Some(pieces) => Pieces::Known(Bitfield::none(pieces)),
                None => Pieces::Unknown {
                    first: First::Nothing,
                    haves: BTreeSet::new(),
                },
            },
            requested: Vec::new(),
            late: VecDeque::new(),
            peer_requested: Vec::new(),
            allowed_to_us: BTreeSet::new(),
            allowed_to_peer: BTreeSet::new(),
            peer_extensions: Extensions::default(),
        }
    }

    /// Says how many pieces the torrent has, once that is known, and checks
    /// what the peer has said about them so far. Does nothing if it was
    /// known already.
    ///
    /// The [`Decoder`] of the connection has to be
    /// [told](Decoder::set_pieces) as well.
    pub fn set_pieces(&mut self, pieces: u32) -> Result<(), Violation> {
        let Pieces::Unknown { first, haves } = &self.peer_pieces else {
            return Ok(());
        };
        let mut known = match first {
            First::Nothing => Bitfield::none(pieces),
            First::All => Bitfield::all(pieces),
            First::Bits(bytes) => {
                Bitfield::from_bytes(bytes, pieces).map_err(Violation::Bitfield)?
            }
        };
        let last_named = haves.last().max(self.allowed_to_us.last());
        if let Some(&index) = last_named
            && index >= pieces
        {
            return Err(Violation::PieceIndex { index, pieces });
        }
        for index in haves {
            known.set(*index);
        }
        self.peer_pieces = Pieces::Known(known);
        Ok(())
    }

    /// Takes a message from the peer.
    ///
    /// After an error the connection should be closed. Nothing of the
    /// message was taken over, so the state still says how things stood.
    pub fn receive<'a>(&mut self, message: Message<'a>) -> Result<Event<'a>, Violation> {
        self.check_agreed(&message)?;
        let event = match message {
            Message::KeepAlive | Message::Unknown { .. } => Event::Nothing,
            Message::Choke => {
                self.peer.choking = true;
                let dropped = if self.fast {
                    Vec::new()
                } else {
                    mem::take(&mut self.requested)
                };
                for block in &dropped {
                    self.remember_late(*block);
                }
                Event::Choked { dropped }
            }
            Message::Unchoke => {
                self.peer.choking = false;
                Event::Unchoked
            }
            Message::Interested => {
                self.peer.interested = true;
                Event::Interested
            }
            Message::NotInterested => {
                self.peer.interested = false;
                Event::NotInterested
            }
            Message::Have(index) => {
                self.check_index(index)?;
                let new = match &mut self.peer_pieces {
                    Pieces::Known(pieces) => pieces.set(index),
                    // Past the limit it is forgotten. We then know of one
                    // piece less that this peer has, which does no harm.
                    Pieces::Unknown { haves, .. } => {
                        haves.len() < EARLY_HAVES_LIMIT && haves.insert(index)
                    }
                };
                if new {
                    Event::Have(index)
                } else {
                    Event::Nothing
                }
            }
            Message::Bitfield(bytes) => {
                self.peer.check_first(id::BITFIELD)?;
                self.receive_bitfield(bytes)?;
                Event::Pieces
            }
            Message::HaveAll => {
                self.peer.check_first(id::HAVE_ALL)?;
                match &mut self.peer_pieces {
                    Pieces::Known(pieces) => *pieces = Bitfield::all(pieces.pieces()),
                    Pieces::Unknown { first, .. } => *first = First::All,
                }
                Event::Pieces
            }
            Message::HaveNone => {
                self.peer.check_first(id::HAVE_NONE)?;
                Event::Pieces
            }
            Message::Request(block) => self.receive_request(block)?,
            Message::Piece { index, begin, data } => {
                let block = Block {
                    index,
                    begin,
                    // No request is that long, so nothing will match it.
                    length: u32::try_from(data.len()).unwrap_or(u32::MAX),
                };
                if !take(&mut self.requested, block) && !self.take_late(block) {
                    return Err(Violation::NotRequested(block));
                }
                Event::Block { block, data }
            }
            Message::Cancel(block) => {
                self.check_index(block.index)?;
                // With the fast extension it still gets an answer, and stays
                // open until then. If it is not there, our answer and the
                // cancel have crossed.
                let open = if self.fast {
                    self.peer_requested.contains(&block)
                } else {
                    take(&mut self.peer_requested, block)
                };
                if open {
                    Event::Cancelled(block)
                } else {
                    Event::Nothing
                }
            }
            Message::Port(port) => Event::Port(port),
            Message::Suggest(index) => {
                self.check_index(index)?;
                Event::Suggested(index)
            }
            Message::Reject(block) => {
                if !take(&mut self.requested, block) {
                    return Err(Violation::NotRequested(block));
                }
                Event::Rejected(block)
            }
            Message::AllowedFast(index) => {
                self.check_index(index)?;
                let room = self.allowed_to_us.len() < ALLOWED_FAST_LIMIT;
                if room && self.allowed_to_us.insert(index) {
                    Event::AllowedFast(index)
                } else {
                    Event::Nothing
                }
            }
            // From a client that did not ask whether we understand it.
            Message::Extended { .. } if !self.extension_protocol => Event::Nothing,
            Message::Extended { id: 0, payload } => {
                let handshake =
                    ExtendedHandshake::from_bytes(payload).map_err(Violation::Extension)?;
                self.peer_extensions.apply(&handshake.extensions);
                Event::ExtendedHandshake(handshake)
            }
            Message::Extended { id, payload } => Event::Extended { id, payload },
        };
        self.peer.note(&message);
        Ok(event)
    }

    fn receive_bitfield(&mut self, bytes: &[u8]) -> Result<(), Violation> {
        match &mut self.peer_pieces {
            Pieces::Known(pieces) => {
                *pieces =
                    Bitfield::from_bytes(bytes, pieces.pieces()).map_err(Violation::Bitfield)?;
            }
            Pieces::Unknown { first, .. } => {
                let limit = Decoder::UNKNOWN_PIECES_BITFIELD as usize;
                if bytes.len() > limit {
                    return Err(Violation::Bitfield(BitfieldError::Length {
                        expected: limit,
                        actual: bytes.len(),
                    }));
                }
                *first = First::Bits(bytes.to_vec());
            }
        }
        Ok(())
    }

    fn receive_request(&mut self, block: Block) -> Result<Event<'static>, Violation> {
        self.check_request(block, Self::MAX_PEER_REQUEST)?;
        if self.us.choking && !self.fast {
            // It was on its way when we choked the peer, which will ask
            // again later.
            return Ok(Event::Nothing);
        }
        if self.peer_requested.len() >= Self::MAX_PEER_REQUESTS {
            return Err(Violation::TooManyRequests);
        }
        self.peer_requested.push(block);
        if self.us.choking && !self.allowed_to_peer.contains(&block.index) {
            Ok(Event::RequestedWhileChoked(block))
        } else {
            Ok(Event::Requested(block))
        }
    }

    /// Takes a message that is about to be sent to the peer.
    ///
    /// On an error it must not be sent, and nothing has changed. Where it
    /// can only be a race and not a mistake, the caller goes on: a peer can
    /// choke us ([`Violation::Choked`]) or take a request back
    /// ([`Violation::NotRequested`]) while our message is being made.
    pub fn send(&mut self, message: &Message<'_>) -> Result<(), Violation> {
        self.check_agreed(message)?;
        match *message {
            Message::KeepAlive | Message::Port(_) | Message::Unknown { .. } => {}
            Message::Choke => {
                self.us.choking = true;
                if !self.fast {
                    self.peer_requested.clear();
                }
            }
            Message::Unchoke => self.us.choking = false,
            Message::Interested => self.us.interested = true,
            Message::NotInterested => self.us.interested = false,
            Message::Have(index) | Message::Suggest(index) => self.check_index(index)?,
            Message::Bitfield(bytes) => {
                self.us.check_first(id::BITFIELD)?;
                if let Pieces::Known(pieces) = &self.peer_pieces {
                    Bitfield::from_bytes(bytes, pieces.pieces()).map_err(Violation::Bitfield)?;
                }
            }
            Message::HaveAll => self.us.check_first(id::HAVE_ALL)?,
            Message::HaveNone => self.us.check_first(id::HAVE_NONE)?,
            Message::Request(block) => {
                self.check_request(block, BLOCK_SIZE)?;
                if !self.may_request(block.index) {
                    return Err(Violation::Choked(block));
                }
                self.requested.push(block);
            }
            Message::Piece { index, begin, data } => {
                let block = Block {
                    index,
                    begin,
                    length: u32::try_from(data.len()).unwrap_or(u32::MAX),
                };
                self.answer(block)?;
            }
            Message::Cancel(block) => {
                // With the fast extension the peer still answers it.
                if !self.fast && take(&mut self.requested, block) {
                    self.remember_late(block);
                }
            }
            Message::Reject(block) => self.answer(block)?,
            Message::AllowedFast(index) => {
                self.check_index(index)?;
                self.allowed_to_peer.insert(index);
            }
            Message::Extended { .. } if self.extension_protocol => {}
            Message::Extended { .. } => return Err(Violation::NotAgreed { id: id::EXTENDED }),
        }
        self.us.note(message);
        Ok(())
    }

    /// Closes a request of the peer with the answer we send.
    fn answer(&mut self, block: Block) -> Result<(), Violation> {
        if take(&mut self.peer_requested, block) {
            Ok(())
        } else {
            Err(Violation::NotRequested(block))
        }
    }

    /// True if the fast extension (BEP 6) is in use.
    pub fn is_fast(&self) -> bool {
        self.fast
    }

    /// True if the extension protocol (BEP 10) is in use, in which case both
    /// sides send an [`ExtendedHandshake`] first of all.
    pub fn has_extension_protocol(&self) -> bool {
        self.extension_protocol
    }

    /// True while we do not serve the peer.
    pub fn is_choking_peer(&self) -> bool {
        self.us.choking
    }

    /// True if we told the peer that we want something from it.
    pub fn is_interested(&self) -> bool {
        self.us.interested
    }

    /// True while the peer does not serve us.
    pub fn is_choked_by_peer(&self) -> bool {
        self.peer.choking
    }

    /// True if the peer wants something from us.
    pub fn is_peer_interested(&self) -> bool {
        self.peer.interested
    }

    /// True if a request for piece `index` may be sent now: the peer does
    /// not choke us, or it lets us have this piece all the same.
    ///
    /// Whether the peer has the piece is another question, for
    /// [`peer_pieces`](Self::peer_pieces): peers also allow pieces they do
    /// not have.
    pub fn may_request(&self, index: u32) -> bool {
        !self.peer.choking || self.allowed_to_us.contains(&index)
    }

    /// The pieces the peer has, or `None` while the number of pieces is not
    /// known. A peer that has not said anything about them has none.
    pub fn peer_pieces(&self) -> Option<&Bitfield> {
        match &self.peer_pieces {
            Pieces::Known(pieces) => Some(pieces),
            Pieces::Unknown { .. } => None,
        }
    }

    /// The pieces the peer lets us download while it chokes us, in order.
    pub fn allowed_fast(&self) -> impl ExactSizeIterator<Item = u32> {
        self.allowed_to_us.iter().copied()
    }

    /// Our requests that wait for an answer, oldest first. To be asked for
    /// elsewhere when the connection ends.
    pub fn requested(&self) -> &[Block] {
        &self.requested
    }

    /// The peer's requests that wait for our answer, oldest first. A request
    /// leaves the list when its block, or a reject, goes through
    /// [`send`](Self::send).
    pub fn peer_requested(&self) -> &[Block] {
        &self.peer_requested
    }

    /// The peer's requests that have to be rejected after we choked it: all
    /// that are open, except for pieces we let it have while choked. Always
    /// empty without the fast extension, or while the peer is not choked.
    ///
    /// Send the choke first and the rejects after it, so that the peer does
    /// not ask again.
    pub fn to_reject(&self) -> impl Iterator<Item = Block> {
        self.peer_requested.iter().copied().filter(|block| {
            self.us.choking && self.fast && !self.allowed_to_peer.contains(&block.index)
        })
    }

    /// The extensions the peer speaks and the numbers it wants them to
    /// carry, from all its extended handshakes so far.
    pub fn peer_extensions(&self) -> &Extensions {
        &self.peer_extensions
    }

    /// About how much heap memory the connection takes, in bytes.
    pub fn memory(&self) -> usize {
        // Tree nodes are at least half full in the worst case.
        const SET_ENTRY: usize = 2 * size_of::<u32>() + 2;
        const NAME: usize = 2 * (size_of::<String>() + 1);
        let blocks =
            self.requested.capacity() + self.late.capacity() + self.peer_requested.capacity();
        let mut set_entries = self.allowed_to_us.len() + self.allowed_to_peer.len();
        let bits = match &self.peer_pieces {
            Pieces::Known(pieces) => pieces.as_bytes().len(),
            Pieces::Unknown { first, haves } => {
                set_entries += haves.len();
                match first {
                    First::Bits(bytes) => bytes.capacity(),
                    First::Nothing | First::All => 0,
                }
            }
        };
        let names = self
            .peer_extensions
            .iter()
            .map(|(name, _)| NAME + name.len());
        blocks * size_of::<Block>() + set_entries * SET_ENTRY + bits + names.sum::<usize>()
    }

    /// Checks that a message of the fast extension may be used at all.
    fn check_agreed(&self, message: &Message<'_>) -> Result<(), Violation> {
        match (message, message.id()) {
            (
                Message::Suggest(_)
                | Message::HaveAll
                | Message::HaveNone
                | Message::Reject(_)
                | Message::AllowedFast(_),
                Some(id),
            ) if !self.fast => Err(Violation::NotAgreed { id }),
            _ => Ok(()),
        }
    }

    /// Checks that there is a piece `index`, or that there could be one as
    /// long as nobody knows.
    fn check_index(&self, index: u32) -> Result<(), Violation> {
        let pieces = match &self.peer_pieces {
            Pieces::Known(pieces) => pieces.pieces(),
            Pieces::Unknown { .. } => 8 * Decoder::UNKNOWN_PIECES_BITFIELD,
        };
        if index >= pieces {
            return Err(Violation::PieceIndex { index, pieces });
        }
        Ok(())
    }

    fn check_request(&self, block: Block, longest: u32) -> Result<(), Violation> {
        self.check_index(block.index)?;
        let fits = (1..=longest).contains(&block.length)
            && block.begin.checked_add(block.length).is_some();
        if fits {
            Ok(())
        } else {
            Err(Violation::RequestLength(block))
        }
    }

    fn remember_late(&mut self, block: Block) {
        if self.late.len() >= LATE_LIMIT {
            self.late.pop_front();
        }
        self.late.push_back(block);
    }

    fn take_late(&mut self, block: Block) -> bool {
        let found = self.late.iter().position(|late| *late == block);
        found.is_some_and(|at| self.late.remove(at).is_some())
    }
}

/// Removes the first entry equal to `block`. False if there is none.
fn take(blocks: &mut Vec<Block>, block: Block) -> bool {
    let found = blocks.iter().position(|open| *open == block);
    found.map(|at| blocks.remove(at)).is_some()
}

/// What a message from the peer amounts to, for the code that decides what
/// to do about it.
#[derive(Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Event<'a> {
    /// Nothing to act on: a keep-alive, a message we do not know, or one
    /// that says what we knew or that came too late to matter.
    Nothing,
    /// The peer stopped serving us.
    Choked {
        /// Our open requests, which the peer has dropped: they have to be
        /// asked for again, here or elsewhere. Empty with the fast
        /// extension, where the peer answers each of them.
        dropped: Vec<Block>,
    },
    /// The peer serves us from now on.
    Unchoked,
    /// The peer wants something from us.
    Interested,
    /// The peer wants nothing from us.
    NotInterested,
    /// The peer has said which pieces it has, all at once: see
    /// [`Connection::peer_pieces`]. Only ever the first news about them.
    Pieces,
    /// The peer has one more piece.
    Have(u32),
    /// The peer asks for a block and is to get it. Nobody has checked yet
    /// that we have the piece, nor that the block ends within it.
    Requested(Block),
    /// The peer asks for a block though we choke it; only with the fast
    /// extension, where it has to be told: send [`Message::Reject`]. Without
    /// the extension such a request is dropped and reported as
    /// [`Nothing`](Self::Nothing).
    RequestedWhileChoked(Block),
    /// The peer no longer wants a block it asked for. Without the fast
    /// extension the request is gone; with it, it still has to be answered
    /// with a reject or the block.
    Cancelled(Block),
    /// A block we asked for. Nobody has checked its contents.
    ///
    /// Without the fast extension it can be one that we have taken back or
    /// that a choke had dropped, so it may have arrived from elsewhere in
    /// the meantime.
    Block {
        /// Where it belongs.
        block: Block,
        /// Its bytes, as many as `block.length` says.
        data: &'a [u8],
    },
    /// The peer will not send a block we asked for.
    Rejected(Block),
    /// The peer would like us to ask for this piece.
    Suggested(u32),
    /// We may ask for this piece even while the peer chokes us. It does not
    /// mean that the peer has it.
    AllowedFast(u32),
    /// The UDP port of the peer's DHT node.
    Port(u16),
    /// The peer's extended handshake. Its extensions are already part of
    /// [`Connection::peer_extensions`]; it may come more than once, and then
    /// holds only what changed.
    ExtendedHandshake(ExtendedHandshake),
    /// A message of an extension.
    Extended {
        /// The number we gave the extension in our extended handshake. The
        /// peer may also use one we never gave out; ignore those.
        id: u8,
        /// The message, to be read by the extension.
        payload: &'a [u8],
    },
}

impl fmt::Debug for Event<'_> {
    /// Blocks and payloads are shown by their length, so that a log line
    /// stays a line.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Nothing => f.write_str("Nothing"),
            Self::Choked { dropped } => write!(f, "Choked {{ dropped: {dropped:?} }}"),
            Self::Unchoked => f.write_str("Unchoked"),
            Self::Interested => f.write_str("Interested"),
            Self::NotInterested => f.write_str("NotInterested"),
            Self::Pieces => f.write_str("Pieces"),
            Self::Have(index) => write!(f, "Have({index})"),
            Self::Requested(block) => write!(f, "Requested({block:?})"),
            Self::RequestedWhileChoked(block) => write!(f, "RequestedWhileChoked({block:?})"),
            Self::Cancelled(block) => write!(f, "Cancelled({block:?})"),
            Self::Block { block, .. } => write!(f, "Block({block:?})"),
            Self::Rejected(block) => write!(f, "Rejected({block:?})"),
            Self::Suggested(index) => write!(f, "Suggested({index})"),
            Self::AllowedFast(index) => write!(f, "AllowedFast({index})"),
            Self::Port(port) => write!(f, "Port({port})"),
            Self::ExtendedHandshake(handshake) => handshake.fmt(f),
            Self::Extended { id, payload } => {
                write!(
                    f,
                    "Extended {{ id: {id}, payload: {} bytes }}",
                    payload.len()
                )
            }
        }
    }
}

/// A message that the protocol does not allow where it stands.
///
/// From [`Connection::receive`]: the peer is broken or hostile, and the
/// connection should be closed. From [`Connection::send`]: the message must
/// not be sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Violation {
    /// A bitfield, "have all" or "have none" that is not the first word
    /// about pieces, or not the only one.
    NotFirst {
        /// Which of the three messages.
        id: u8,
    },
    /// A bitfield that is not one of this torrent.
    Bitfield(BitfieldError),
    /// A piece the torrent does not have.
    PieceIndex {
        /// The piece, counted from 0.
        index: u32,
        /// How many pieces there are, or could be if that is not known.
        pieces: u32,
    },
    /// A request for no bytes at all, for more than
    /// [`Connection::MAX_PEER_REQUEST`] (or, from us, [`BLOCK_SIZE`]), or for
    /// bytes past the 4 GiB a piece may have.
    RequestLength(Block),
    /// A block, or a reject, for which there is no open request.
    NotRequested(Block),
    /// A message of an extension that the two sides did not agree on.
    NotAgreed {
        /// Which message.
        id: u8,
    },
    /// More than [`Connection::MAX_PEER_REQUESTS`] open requests.
    TooManyRequests,
    /// Only when sending: a request while the peer chokes us.
    Choked(Block),
    /// An extended handshake that cannot be read.
    Extension(ExtensionError),
}

impl fmt::Display for Violation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let place = |f: &mut fmt::Formatter<'_>, block: &Block| {
            write!(
                f,
                " ({} bytes at {} of piece {})",
                block.length, block.begin, block.index
            )
        };
        match self {
            Self::NotFirst { id } => {
                write!(f, "message {id} lists all pieces and may only come first")
            }
            Self::Bitfield(error) => error.fmt(f),
            Self::PieceIndex { index, pieces } => {
                write!(f, "a message names piece {index}, and there are {pieces}")
            }
            Self::RequestLength(block) => {
                f.write_str("a request has a length that is not allowed")?;
                place(f, block)
            }
            Self::NotRequested(block) => {
                f.write_str("an answer has no request")?;
                place(f, block)
            }
            Self::NotAgreed { id } => write!(
                f,
                "message {id} belongs to an extension that was not agreed on"
            ),
            Self::TooManyRequests => write!(
                f,
                "a peer has more than {} open requests",
                Connection::MAX_PEER_REQUESTS
            ),
            Self::Choked(block) => {
                f.write_str("a request while the peer is choking")?;
                place(f, block)
            }
            Self::Extension(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for Violation {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Bitfield(error) => Some(error),
            Self::Extension(error) => Some(error),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FAST: Reserved = Reserved::NONE.with_fast().with_extension_protocol();

    fn plain() -> Connection {
        Connection::new(Reserved::NONE, FAST, Some(10))
    }

    fn fast() -> Connection {
        Connection::new(FAST, FAST, Some(10))
    }

    fn block(index: u32) -> Block {
        Block {
            index,
            begin: 0,
            length: 4,
        }
    }

    fn piece(index: u32) -> Message<'static> {
        Message::Piece {
            index,
            begin: 0,
            data: b"data",
        }
    }

    /// A connection on which we may ask and have asked for pieces 1 and 2.
    fn asked(mut connection: Connection) -> Connection {
        connection.receive(Message::Unchoke).unwrap();
        for index in [1, 2] {
            connection.send(&Message::Request(block(index))).unwrap();
        }
        connection
    }

    #[test]
    fn it_starts_choked_and_without_interest() {
        let connection = plain();
        assert!(connection.is_choking_peer() && connection.is_choked_by_peer());
        assert!(!connection.is_interested() && !connection.is_peer_interested());
        assert!(connection.peer_pieces().unwrap().is_none());
        // An extension needs both sides.
        assert!(!connection.is_fast() && !connection.has_extension_protocol());
        assert!(fast().is_fast() && fast().has_extension_protocol());
    }

    #[test]
    fn both_sides_have_their_own_choke_and_interest() {
        let mut connection = plain();
        connection.send(&Message::Interested).unwrap();
        assert!(connection.is_interested() && !connection.is_peer_interested());
        assert_eq!(connection.receive(Message::Unchoke), Ok(Event::Unchoked));
        assert!(!connection.is_choked_by_peer() && connection.is_choking_peer());
        assert_eq!(
            connection.receive(Message::Interested),
            Ok(Event::Interested)
        );
        connection.send(&Message::Unchoke).unwrap();
        connection.send(&Message::NotInterested).unwrap();
        assert!(!connection.is_interested() && connection.is_peer_interested());
        assert!(!connection.is_choking_peer());
        assert_eq!(
            connection.receive(Message::NotInterested),
            Ok(Event::NotInterested)
        );
        connection.send(&Message::Choke).unwrap();
        assert!(connection.is_choking_peer() && !connection.is_peer_interested());
        assert_eq!(connection.receive(Message::KeepAlive), Ok(Event::Nothing));
    }

    #[test]
    fn a_bitfield_must_be_right() {
        let refused = |bytes| {
            let mut connection = plain();
            let result = connection.receive(Message::Bitfield(bytes));
            assert!(connection.peer_pieces().unwrap().is_none());
            assert_eq!(
                connection.send(&Message::Bitfield(bytes)).err(),
                result.clone().err()
            );
            result
        };
        assert_eq!(
            refused(&[0, 0x20]),
            Err(Violation::Bitfield(BitfieldError::SpareBits))
        );
        for bytes in [&[][..], &[0], &[0, 0, 0]] {
            assert_eq!(
                refused(bytes),
                Err(Violation::Bitfield(BitfieldError::Length {
                    expected: 2,
                    actual: bytes.len()
                }))
            );
        }
        let mut connection = plain();
        let pieces = Message::Bitfield(&[0x81, 0x40]);
        assert_eq!(connection.receive(pieces), Ok(Event::Pieces));
        assert_eq!(
            connection.peer_pieces().unwrap().iter().collect::<Vec<_>>(),
            [0, 7, 9]
        );
        assert_eq!(connection.receive(Message::Have(9)), Ok(Event::Nothing));
        assert_eq!(connection.receive(Message::Have(8)), Ok(Event::Have(8)));
        // A second one, even the same.
        assert_eq!(
            connection.receive(pieces),
            Err(Violation::NotFirst { id: 5 })
        );
        assert_eq!(connection.peer_pieces().unwrap().count(), 4);
    }

    #[test]
    fn a_bitfield_comes_before_everything_that_is_not_setup() {
        let opening = [
            (Message::Bitfield(&[0, 0]), 5),
            (Message::HaveAll, 14),
            (Message::HaveNone, 15),
        ];
        let setup = [
            Message::KeepAlive,
            Message::Port(1),
            Message::Extended {
                id: 0,
                payload: b"de",
            },
            Message::Unknown {
                id: 99,
                payload: b"",
            },
        ];
        let others = [
            Message::Choke,
            Message::Unchoke,
            Message::Interested,
            Message::NotInterested,
            Message::Have(1),
            Message::AllowedFast(1),
            Message::Suggest(1),
            Message::Bitfield(&[0, 0]),
            Message::HaveAll,
            Message::HaveNone,
        ];
        for (first, id) in opening {
            let mut connection = fast();
            for message in setup {
                connection.receive(message).unwrap();
                connection.send(&message).unwrap();
            }
            assert_eq!(connection.receive(first), Ok(Event::Pieces));
            assert_eq!(connection.send(&first), Ok(()));
            for other in others {
                let mut connection = fast();
                connection.receive(other).unwrap();
                connection.send(&other).unwrap();
                let refused = Violation::NotFirst { id };
                assert_eq!(connection.receive(first), Err(refused), "{other:?}");
                assert_eq!(connection.send(&first), Err(refused), "{other:?}");
            }
        }
    }

    #[test]
    fn all_and_none_stand_in_for_the_bitfield() {
        let mut connection = fast();
        connection.receive(Message::HaveAll).unwrap();
        assert!(connection.peer_pieces().unwrap().is_all());
        let mut connection = fast();
        connection.receive(Message::HaveNone).unwrap();
        assert!(connection.peer_pieces().unwrap().is_none());
    }

    #[test]
    fn fast_messages_need_the_extension() {
        for (message, id) in [
            (Message::Suggest(1), 13),
            (Message::HaveAll, 14),
            (Message::HaveNone, 15),
            (Message::Reject(block(1)), 16),
            (Message::AllowedFast(1), 17),
        ] {
            let refused = Violation::NotAgreed { id };
            // One side alone is not enough, whichever it is.
            for (ours, theirs) in [(Reserved::NONE, FAST), (FAST, Reserved::NONE)] {
                let mut connection = Connection::new(ours, theirs, Some(10));
                assert_eq!(connection.receive(message), Err(refused));
                assert_eq!(connection.send(&message), Err(refused));
            }
        }
    }

    #[test]
    fn a_piece_past_the_last_is_refused() {
        let refused = Err(Violation::PieceIndex {
            index: 10,
            pieces: 10,
        });
        for message in [
            Message::Have(10),
            Message::Request(block(10)),
            Message::Cancel(block(10)),
            Message::Suggest(10),
            Message::AllowedFast(10),
        ] {
            assert_eq!(fast().receive(message), refused);
        }
        for message in [
            Message::Have(10),
            Message::Request(block(10)),
            Message::Suggest(10),
            Message::AllowedFast(10),
        ] {
            assert_eq!(fast().send(&message).err(), refused.clone().err());
        }
        assert_eq!(fast().receive(Message::Have(9)), Ok(Event::Have(9)));
    }

    #[test]
    fn a_block_closes_the_request_it_answers() {
        for connection in [plain(), fast()] {
            let mut connection = asked(connection);
            assert_eq!(connection.requested(), [block(1), block(2)]);
            assert_eq!(
                connection.receive(piece(1)),
                Ok(Event::Block {
                    block: block(1),
                    data: b"data"
                })
            );
            assert_eq!(connection.requested(), [block(2)]);
            // Again; never asked for; another length than was asked for.
            let other = Message::Piece {
                index: 2,
                begin: 0,
                data: b"dat",
            };
            for message in [piece(1), piece(3), other] {
                assert!(matches!(
                    connection.receive(message),
                    Err(Violation::NotRequested(_))
                ));
            }
            assert_eq!(connection.requested(), [block(2)]);
        }
    }

    #[test]
    fn a_choke_drops_requests_without_the_fast_extension() {
        let mut connection = asked(plain());
        assert_eq!(
            connection.receive(Message::Choke),
            Ok(Event::Choked {
                dropped: vec![block(1), block(2)]
            })
        );
        assert!(connection.requested().is_empty());
        assert_eq!(
            connection.send(&Message::Request(block(3))),
            Err(Violation::Choked(block(3)))
        );
        // A block that was on its way is taken, once.
        assert!(matches!(
            connection.receive(piece(1)),
            Ok(Event::Block { .. })
        ));
        assert_eq!(
            connection.receive(piece(1)),
            Err(Violation::NotRequested(block(1)))
        );
        // Asked for again after an unchoke, both answers may come.
        connection.receive(Message::Unchoke).unwrap();
        connection.send(&Message::Request(block(2))).unwrap();
        for _ in 0..2 {
            assert!(connection.receive(piece(2)).is_ok());
        }
        assert!(connection.receive(piece(2)).is_err());
    }

    #[test]
    fn a_choke_keeps_requests_with_the_fast_extension() {
        let mut connection = asked(fast());
        assert_eq!(
            connection.receive(Message::Choke),
            Ok(Event::Choked { dropped: vec![] })
        );
        assert_eq!(connection.requested(), [block(1), block(2)]);
        // Each gets its one answer.
        assert!(connection.receive(piece(1)).is_ok());
        assert_eq!(
            connection.receive(Message::Reject(block(2))),
            Ok(Event::Rejected(block(2)))
        );
        assert!(connection.requested().is_empty());
        for message in [piece(1), Message::Reject(block(2))] {
            assert!(matches!(
                connection.receive(message),
                Err(Violation::NotRequested(_))
            ));
        }
    }

    #[test]
    fn our_choke_does_the_same_to_the_peer() {
        for connection in [plain(), fast()] {
            let mut connection = connection;
            connection.send(&Message::Unchoke).unwrap();
            if connection.is_fast() {
                connection.send(&Message::AllowedFast(2)).unwrap();
            }
            for index in [1, 2] {
                let event = connection.receive(Message::Request(block(index)));
                assert_eq!(event, Ok(Event::Requested(block(index))));
            }
            assert_eq!(connection.to_reject().count(), 0);
            connection.send(&Message::Choke).unwrap();
            if connection.is_fast() {
                assert_eq!(connection.peer_requested(), [block(1), block(2)]);
                let rejects: Vec<_> = connection.to_reject().collect();
                assert_eq!(rejects, [block(1)], "piece 2 is allowed");
                connection.send(&Message::Reject(block(1))).unwrap();
                connection.send(&piece(2)).unwrap();
            } else {
                assert_eq!(connection.to_reject().count(), 0);
                assert_eq!(
                    connection.send(&piece(1)),
                    Err(Violation::NotRequested(block(1)))
                );
            }
            assert!(connection.peer_requested().is_empty());
        }
    }

    #[test]
    fn requests_while_we_choke() {
        let request = Message::Request(block(1));
        // Dropped without a word, as the peer expects.
        let mut connection = plain();
        assert_eq!(connection.receive(request), Ok(Event::Nothing));
        assert!(connection.peer_requested().is_empty());
        // Has to be told.
        let mut connection = fast();
        assert_eq!(
            connection.receive(request),
            Ok(Event::RequestedWhileChoked(block(1)))
        );
        assert_eq!(connection.to_reject().collect::<Vec<_>>(), [block(1)]);
        connection.send(&Message::Reject(block(1))).unwrap();
        // Unless the piece was allowed.
        connection.send(&Message::AllowedFast(1)).unwrap();
        assert_eq!(connection.receive(request), Ok(Event::Requested(block(1))));
    }

    #[test]
    fn an_allowed_piece_may_be_asked_for_while_choked() {
        let mut connection = fast();
        let allowed = Message::AllowedFast(4);
        assert_eq!(connection.receive(allowed), Ok(Event::AllowedFast(4)));
        assert_eq!(connection.receive(allowed), Ok(Event::Nothing));
        assert!(connection.may_request(4) && !connection.may_request(5));
        assert_eq!(connection.allowed_fast().collect::<Vec<_>>(), [4]);
        assert_eq!(connection.send(&Message::Request(block(4))), Ok(()));
        assert_eq!(
            connection.send(&Message::Request(block(5))),
            Err(Violation::Choked(block(5)))
        );
        // It says nothing about what the peer has.
        assert!(connection.peer_pieces().unwrap().is_none());
    }

    #[test]
    fn the_length_of_a_request_has_limits() {
        let request = |begin, length| Block {
            index: 0,
            begin,
            length,
        };
        for (block, received, sent) in [
            (request(0, 0), false, false),
            (request(0, 1), true, true),
            (request(0, BLOCK_SIZE), true, true),
            (request(0, BLOCK_SIZE + 1), true, false),
            (request(0, 128 * 1024), true, false),
            (request(0, 128 * 1024 + 1), false, false),
            (request(0, u32::MAX), false, false),
            (request(u32::MAX, 1), false, false),
            (request(u32::MAX - 1, 1), true, true),
        ] {
            let mut connection = plain();
            connection.send(&Message::Unchoke).unwrap();
            connection.receive(Message::Unchoke).unwrap();
            let refused = Violation::RequestLength(block);
            let result = connection.receive(Message::Request(block));
            assert_eq!(result.err(), (!received).then_some(refused), "{block:?}");
            let result = connection.send(&Message::Request(block));
            assert_eq!(result.err(), (!sent).then_some(refused), "{block:?}");
        }
    }

    #[test]
    fn a_peer_cannot_ask_without_end() {
        for connection in [plain(), fast()] {
            let mut connection = connection;
            connection.send(&Message::Unchoke).unwrap();
            for _ in 0..Connection::MAX_PEER_REQUESTS {
                connection.receive(Message::Request(block(1))).unwrap();
            }
            assert_eq!(
                connection.receive(Message::Request(block(1))),
                Err(Violation::TooManyRequests)
            );
            connection.send(&piece(1)).unwrap();
            assert!(connection.receive(Message::Request(block(1))).is_ok());
        }
    }

    #[test]
    fn a_cancel_from_the_peer() {
        for connection in [plain(), fast()] {
            let mut connection = connection;
            connection.send(&Message::Unchoke).unwrap();
            connection.receive(Message::Request(block(1))).unwrap();
            let cancel = Message::Cancel(block(1));
            assert_eq!(connection.receive(cancel), Ok(Event::Cancelled(block(1))));
            if connection.is_fast() {
                // Still to be answered.
                assert_eq!(connection.peer_requested(), [block(1)]);
                connection.send(&Message::Reject(block(1))).unwrap();
            }
            assert!(connection.peer_requested().is_empty());
            // One that crossed our answer.
            assert_eq!(connection.receive(cancel), Ok(Event::Nothing));
        }
    }

    #[test]
    fn a_block_may_cross_our_cancel() {
        let mut connection = asked(plain());
        connection.send(&Message::Cancel(block(1))).unwrap();
        assert_eq!(connection.requested(), [block(2)]);
        assert!(connection.receive(piece(1)).is_ok());
        assert!(connection.receive(piece(1)).is_err());

        let mut connection = asked(fast());
        connection.send(&Message::Cancel(block(1))).unwrap();
        assert_eq!(connection.requested(), [block(1), block(2)]);
        assert!(connection.receive(Message::Reject(block(1))).is_ok());
        assert_eq!(connection.requested(), [block(2)]);
        // Taking back what is not open changes nothing.
        connection.send(&Message::Cancel(block(7))).unwrap();
        assert!(connection.receive(piece(7)).is_err());
    }

    #[test]
    fn what_is_said_before_the_piece_count_is_known_is_kept() {
        let unknown = || Connection::new(FAST, FAST, None);
        let pieces =
            |connection: &Connection| connection.peer_pieces().unwrap().iter().collect::<Vec<_>>();

        let mut connection = unknown();
        let first = Message::Bitfield(&[0x80, 0x00]);
        assert_eq!(connection.receive(first), Ok(Event::Pieces));
        assert_eq!(connection.receive(Message::Have(9)), Ok(Event::Have(9)));
        assert_eq!(connection.receive(Message::Have(9)), Ok(Event::Nothing));
        assert_eq!(connection.peer_pieces(), None);
        // Not this torrent's: refused, and still open for the right number.
        assert_eq!(
            connection.set_pieces(17),
            Err(Violation::Bitfield(BitfieldError::Length {
                expected: 3,
                actual: 2
            }))
        );
        assert_eq!(
            connection.set_pieces(9),
            Err(Violation::PieceIndex {
                index: 9,
                pieces: 9
            })
        );
        connection.set_pieces(10).unwrap();
        assert_eq!(pieces(&connection), [0, 9]);
        // Known is known.
        connection.set_pieces(3).unwrap();
        assert_eq!(connection.peer_pieces().unwrap().pieces(), 10);

        let mut connection = unknown();
        connection.receive(Message::HaveAll).unwrap();
        connection.receive(Message::Have(1)).unwrap();
        connection.set_pieces(3).unwrap();
        assert_eq!(pieces(&connection), [0, 1, 2]);

        let mut connection = unknown();
        connection.receive(Message::HaveNone).unwrap();
        connection.receive(Message::AllowedFast(5)).unwrap();
        assert!(connection.set_pieces(5).is_err());
        connection.set_pieces(6).unwrap();
        assert!(pieces(&connection).is_empty());

        let most = 8 * Decoder::UNKNOWN_PIECES_BITFIELD;
        assert!(unknown().receive(Message::Have(most - 1)).is_ok());
        assert_eq!(
            unknown().receive(Message::Have(most)),
            Err(Violation::PieceIndex {
                index: most,
                pieces: most
            })
        );
        let long = vec![0; Decoder::UNKNOWN_PIECES_BITFIELD as usize + 1];
        assert!(unknown().receive(Message::Bitfield(&long)).is_err());
    }

    #[test]
    fn extended_handshakes_add_up() {
        let mut connection = fast();
        let mut receive = |payload| connection.receive(Message::Extended { id: 0, payload });
        let Ok(Event::ExtendedHandshake(first)) =
            receive(b"d1:md11:ut_metadatai3e6:ut_pexi1ee13:metadata_sizei5ee")
        else {
            panic!("not a handshake");
        };
        assert_eq!(first.metadata_size, Some(5));
        assert!(receive(b"d1:md11:ut_metadatai0e6:ut_pexi4eee").is_ok());
        assert_eq!(
            receive(b"nonsense"),
            Err(Violation::Extension(ExtensionError::NotADictionary))
        );
        let extensions = connection.peer_extensions();
        assert_eq!(extensions.id("ut_metadata"), None);
        assert_eq!(extensions.id("ut_pex"), Some(4));
        let message = Message::Extended {
            id: 7,
            payload: b"xyz",
        };
        assert_eq!(
            connection.receive(message),
            Ok(Event::Extended {
                id: 7,
                payload: b"xyz"
            })
        );
        assert_eq!(connection.send(&message), Ok(()));
        // Not agreed on: ignored from the peer, refused from us.
        assert_eq!(plain().receive(message), Ok(Event::Nothing));
        assert_eq!(plain().send(&message), Err(Violation::NotAgreed { id: 20 }));
    }

    #[test]
    fn what_a_peer_can_make_us_remember_is_bounded() {
        // Every index there is, as `have` and as "allowed fast".
        let mut connection = Connection::new(FAST, FAST, None);
        for index in 0..10_000 {
            connection.receive(Message::Have(index)).unwrap();
            connection.receive(Message::AllowedFast(index)).unwrap();
        }
        assert_eq!(connection.allowed_fast().len(), ALLOWED_FAST_LIMIT);
        assert!(connection.memory() < 64 * 1024, "{}", connection.memory());
        connection.set_pieces(10_000).unwrap();
        assert_eq!(
            connection.peer_pieces().unwrap().count() as usize,
            EARLY_HAVES_LIMIT
        );

        // Choking and unchoking for as long as we keep asking.
        let mut connection = plain();
        for _ in 0..100 {
            connection.receive(Message::Unchoke).unwrap();
            for begin in 0..100 {
                let request = Block {
                    index: 1,
                    begin,
                    length: 4,
                };
                connection.send(&Message::Request(request)).unwrap();
            }
            connection.receive(Message::Choke).unwrap();
        }
        assert_eq!(connection.late.len(), LATE_LIMIT);
        assert!(connection.memory() < 64 * 1024, "{}", connection.memory());
    }

    #[test]
    fn a_long_block_does_not_flood_a_log() {
        let event = Event::Block {
            block: Block {
                index: 1,
                begin: 2,
                length: 16384,
            },
            data: &[0; 16384],
        };
        assert_eq!(
            format!("{event:?}"),
            "Block(Block { index: 1, begin: 2, length: 16384 })"
        );
        assert_eq!(
            Violation::NotRequested(block(3)).to_string(),
            "an answer has no request (4 bytes at 0 of piece 3)"
        );
    }
}
