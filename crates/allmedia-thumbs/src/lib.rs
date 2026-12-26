//! Fetches small pictures of media safely and keeps them in a folder.

mod address;
mod error;
mod folder;
mod key;
mod limits;
mod picture;
mod refusals;
mod slots;
#[cfg(test)]
mod testing;

pub use address::{is_local, is_private};
pub use error::Error;
pub use folder::Thumb;
pub use limits::Limits;
pub use picture::Format;
