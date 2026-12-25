//! `.torrent` files (BEP 3, with the tracker tiers of BEP 12 and the web
//! seeds of BEP 19).

mod error;
mod info;
mod path;

pub use error::{Error, PathProblem, Unsupported};
pub use info::{File, Info};
