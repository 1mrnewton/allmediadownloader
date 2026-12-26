//! Torrents that come from web servers, with and without peers.
//!
//! The servers are on 127.0.0.1, and so the sessions here are allowed to go
//! there. They note every request.

// Helpers, not only tests, may panic when something cannot be set up.
#![allow(clippy::unwrap_used)]

mod common;
#[path = "tracker/servers.rs"]
#[allow(dead_code, reason = "each test file uses its own part of this")]
mod servers;
#[path = "storage/support.rs"]
#[allow(dead_code, reason = "each test file uses its own part of this")]
mod storage_support;
#[path = "session/support.rs"]
#[allow(dead_code, reason = "each test file uses its own part of this")]
mod support;
#[path = "session/web_faults.rs"]
mod web_faults;
#[path = "session/web_seeds.rs"]
mod web_seeds;
#[path = "session/web_server.rs"]
mod web_server;
