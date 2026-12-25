//! Which block to ask which peer for next, and which peers to serve.

mod begun;
mod choker;
mod order;
mod pieces;
mod random;
mod rate;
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
