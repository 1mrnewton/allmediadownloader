//! What a list of downloads shows beside the downloads themselves.
//!
//! - `pictures`: the small picture of each, as a file on this machine
//!
//! What is here knows no job but by its id, asks nobody for the time and
//! writes nothing to the database. The actor owns it, looks after it on its
//! progress tick and tells the UIs what has changed: see `actor::row_facts`.

mod pictures;

use allmedia_net::Net;
use allmedia_thumbs::Thumb;

pub(crate) use pictures::{Fetched, Pictures, picture_failure, picture_request};

use crate::CoreConfig;

/// All of it, for one core.
#[derive(Debug)]
pub(crate) struct RowFacts {
    pub(crate) pictures: Pictures,
}

impl RowFacts {
    /// Waits for the disk while it reads which pictures there are.
    pub(crate) fn new(config: &CoreConfig, net: &Net) -> Self {
        Self {
            pictures: Pictures::open(config, net),
        }
    }
}

/// What of it is about one job. None of this is saved: it is found out again
/// at every start.
#[derive(Debug, Default)]
pub(crate) struct OfJob {
    pub(crate) picture: Option<Thumb>,
}
