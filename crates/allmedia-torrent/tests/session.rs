//! Sessions that find each other on 127.0.0.1 and swap torrents made here.

// Helpers, not only tests, may panic when something cannot be set up.
#![allow(clippy::unwrap_used)]

mod common;
#[path = "session/files.rs"]
mod files;
#[path = "session/limits.rs"]
mod limits;
#[path = "session/restart.rs"]
mod restart;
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
#[path = "session/swarm.rs"]
mod swarm;
#[path = "session/trackers.rs"]
mod trackers;
