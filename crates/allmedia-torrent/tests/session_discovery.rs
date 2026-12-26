//! Sessions on 127.0.0.1 that find each other without a tracker, and that
//! know nothing of a torrent but its name.
//!
//! The DHT here is made of nodes that the tests start. No test asks anybody
//! outside this machine.

// Helpers, not only tests, may panic when something cannot be set up.
#![allow(clippy::unwrap_used)]

mod common;
#[path = "discovery/exchange.rs"]
mod exchange;
#[path = "discovery/liars.rs"]
mod liars;
#[path = "discovery/magnets.rs"]
mod magnets;
#[path = "discovery/network.rs"]
mod network;
#[path = "discovery/private.rs"]
mod private;
#[path = "tracker/servers.rs"]
#[allow(dead_code, reason = "each test file uses its own part of this")]
mod servers;
#[path = "storage/support.rs"]
#[allow(dead_code, reason = "each test file uses its own part of this")]
mod storage_support;
#[path = "session/stranger.rs"]
#[allow(dead_code, reason = "each test file uses its own part of this")]
mod stranger;
#[path = "session/support.rs"]
#[allow(dead_code, reason = "each test file uses its own part of this")]
mod support;
