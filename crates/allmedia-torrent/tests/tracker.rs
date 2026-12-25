//! What is said to trackers and what they answer, without a network.

mod common;

#[path = "tracker/hostile.rs"]
mod hostile;
#[path = "tracker/http.rs"]
mod http;
#[path = "tracker/udp.rs"]
mod udp;
