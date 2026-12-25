//! A magnet link's details from peers (BEP 9): asking for the `info`
//! dictionary, putting it together and giving it out.

mod assembly;
mod serve;

pub use serve::Serve;
