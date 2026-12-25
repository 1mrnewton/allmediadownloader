//! Pieces on disk: which part of which file a block belongs to.

mod error;
mod layout;
mod selection;

pub use error::Error;
pub use layout::{Layout, Span};
pub use selection::Selection;
