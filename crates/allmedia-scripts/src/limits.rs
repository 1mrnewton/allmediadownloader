use std::time::Duration;

/// What a script may use for one link.
///
/// Whoever goes past one of these ends in a [`Fault`](crate::Fault), and the
/// built-in extractor gets its turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// How often `step` is called. The last call has to give the result, so
    /// there is one request less than this at most.
    pub steps: usize,
    /// The size of one request: link, headers and body, in bytes.
    pub request_bytes: usize,
    /// The size of one reply's body, in bytes as they arrive (unpacked, if
    /// they were packed). A longer one is refused and not cut: half a page
    /// would look like a site that changed.
    pub reply_bytes: usize,
    /// The size of the state a script gets back with the reply: the bytes of
    /// all names and texts, and 8 for every value.
    pub state_bytes: usize,
    /// The size of a whole answer, its state included, counted the same way.
    pub answer_bytes: usize,
    /// The memory of the sandbox. A reply has to fit in it, and what the
    /// script makes of it.
    pub memory_bytes: usize,
    /// How long it may take to load the script, and again to call `step`
    /// once. Both happen for every step, so a step can take twice as long.
    /// The caller is released a little later than this at worst, by half of it
    /// or a second, whichever is less.
    pub step_time: Duration,
    /// How long the script may take for the link, with all its requests.
    pub total_time: Duration,
    /// No script is started while this many threads of the process are still
    /// busy with scripts that were given up on
    /// ([`Sandbox::runaway_threads`](allmedia_js::Sandbox::runaway_threads)).
    /// With zero, none is ever started.
    pub runaway_threads: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            steps: 12,
            request_bytes: 64 * 1024,
            // The largest pages of the sites that are built in are around two
            // megabytes.
            reply_bytes: 4 * 1024 * 1024,
            state_bytes: 256 * 1024,
            answer_bytes: 2 * 1024 * 1024,
            memory_bytes: 64 * 1024 * 1024,
            step_time: Duration::from_secs(2),
            total_time: Duration::from_secs(60),
            runaway_threads: 2,
        }
    }
}
