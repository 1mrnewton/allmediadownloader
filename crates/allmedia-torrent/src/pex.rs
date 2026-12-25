//! Peer exchange (BEP 11): peers tell each other whom they are connected to.

mod message;
mod network;
mod outbox;

use std::time::Duration;

pub use message::{PexFlags, PexMessage, PexPeer};
pub use outbox::Outbox;

/// The shortest time between two messages to one peer, by BEP 11.
pub const INTERVAL: Duration = Duration::from_secs(60);
