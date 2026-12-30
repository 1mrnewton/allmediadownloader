//! How long the core waits where a test would have to wait with it.

use std::time::Duration;

use allmedia_store::Store;

use crate::{actor, media};

/// How long the core waits, and for what ([`crate::CoreConfig::waits`]). An app
/// leaves this as it is: it is for tests, which have no time.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Waits {
    /// How long a write waits while another program has the database locked.
    pub lock: Duration,
    /// The pause before what the database did not take is written again. It
    /// doubles with every try that saves nothing, up to a minute.
    pub unsaved: Duration,
    /// The pauses before a link of no known site that was refused is looked
    /// at again.
    pub looks: [Duration; 3],
    /// The pause before a download repeats a request that failed. It doubles
    /// with each. `None`: a file and a stream have their own
    /// ([`allmedia_engine::DownloadOptions::retry_delay`]).
    pub retry: Option<Duration>,
    /// How long a shutdown waits for the downloads to stop.
    pub shutdown: Duration,
}

impl Default for Waits {
    fn default() -> Self {
        Self {
            lock: Store::LOCK_WAIT,
            unsaved: actor::FIRST_PAUSE,
            looks: media::LOOK_WAITS,
            retry: None,
            shutdown: actor::SHUTDOWN_GRACE,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::CoreConfig;

    /// What the app ships with. A test may set something else for itself.
    #[test]
    fn an_app_waits_as_long_as_it_always_has() {
        let shipped = Waits {
            lock: Duration::from_secs(5),
            unsaved: Duration::from_secs(1),
            looks: [500, 1000, 2000].map(Duration::from_millis),
            retry: None,
            shutdown: Duration::from_secs(5),
        };
        assert_eq!(CoreConfig::new("downloads").waits, shipped);
    }
}
