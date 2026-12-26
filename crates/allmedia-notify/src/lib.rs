//! Notifications of the system for downloads that finished or failed, and
//! keeping the computer awake while there is work.

mod batch;
mod note;
mod notifier;
mod text;

pub use batch::{Batches, Event, LONGEST, QUIET};
pub use note::Note;
pub use notifier::{Notifier, Shows, Unavailable, WAITING};
