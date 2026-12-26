//! Fetches small pictures of media safely and keeps them in a folder.

mod address;
mod key;
mod picture;

pub use address::{is_local, is_private};
pub use picture::Format;
