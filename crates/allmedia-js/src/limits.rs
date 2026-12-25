//! The bounds a sandbox enforces.

use std::time::Duration;

/// The largest stack limit the engine accepts. Above it the engine treats the
/// limit as "no check", so larger requests are lowered to this.
pub(crate) const MAX_STACK_BYTES: usize = 16 * 1024 * 1024;

/// What a [`Sandbox`](crate::Sandbox) allows a script to use.
///
/// No field can switch a limit off. Zero does not mean "unlimited": zero
/// memory or zero stack leaves a script nothing to run with, and zero time
/// stops it at its first check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// The most memory the engine may hold for this sandbox, in bytes. It
    /// counts everything the engine allocates: the script's values, its
    /// compiled code and the engine's own built-in objects (about 100 KiB
    /// before any script runs).
    ///
    /// A value handed back to Rust is copied, and the copy may not be larger
    /// than this either. Text that is not plain ASCII is first written out
    /// as UTF-8 inside the engine, so handing it over needs that much room
    /// left under the limit as well.
    ///
    /// This limit also decides how long the worst script can keep one
    /// processor core busy after it has been given up on; see
    /// [`time_per_call`](Self::time_per_call). Do not set it far above what
    /// the scripts need.
    pub memory_bytes: usize,
    /// How much native stack a script may use, in bytes. This is what stops
    /// runaway recursion.
    ///
    /// The sandbox's own thread is created with this much stack and working
    /// room on top, so the limit holds whatever thread the caller is on. One
    /// nested call takes about 1 KiB in an optimised build and about 9 KiB in
    /// a debug build (measured on aarch64 macOS), so the default allows about
    /// a thousand nested calls in a release build and about a hundred in a
    /// debug build. Values above 16 MiB are lowered to 16 MiB.
    pub stack_bytes: usize,
    /// How long one [`eval`](crate::Sandbox::eval), [`run`](crate::Sandbox::run)
    /// or [`call`](crate::Sandbox::call) may take, start to finish.
    ///
    /// Two things enforce it, and they promise different things.
    ///
    /// The caller is always released: it gets
    /// [`JsError::TimeLimit`](crate::JsError) no later than half as long
    /// again as the limit (at least 50 ms, at most a second) after the limit.
    ///
    /// The script itself is stopped by the engine, which looks at the clock
    /// once in every 10,000 loop turns and function calls, and inside its
    /// regular expressions and most of its long-running built-ins. An endless
    /// loop, endless recursion, a runaway regular expression and a promise
    /// chain that never ends are all stopped at the limit. What the engine
    /// cannot stop is a built-in operation that does all its work without
    /// looking at the clock. Measured: searching a large string for a large
    /// piece of text (`indexOf`, `includes`, `split`, `replace`), sorting a
    /// large typed array, turning a large big integer into text. A script
    /// inside one of those, or looping over one, keeps the sandbox's thread
    /// and a processor core busy after the caller has its error: for the
    /// string search the time grows with the square of the string's size
    /// (0.7 s at 400,000 characters, 11 s at 1.6 million, measured), so a
    /// script built for it can go on for hours within the default memory. The
    /// thread ends by itself when the script does.
    /// [`Sandbox::runaway_threads`](crate::Sandbox::runaway_threads) counts
    /// such threads. A lower `memory_bytes` shortens the worst case; only
    /// running the engine in a process of its own, which this crate does not
    /// do, would remove it.
    pub time_per_call: Duration,
}

impl Limits {
    /// The memory limit handed to the engine: never zero, because the engine
    /// reads zero as "no limit".
    pub(crate) fn engine_memory_bytes(&self) -> usize {
        self.memory_bytes.max(1)
    }

    /// The stack limit handed to the engine: never zero and never above
    /// [`MAX_STACK_BYTES`], because the engine reads both as "no check".
    pub(crate) fn engine_stack_bytes(&self) -> usize {
        self.stack_bytes.clamp(1, MAX_STACK_BYTES)
    }
}

/// Room for a site's player code, a script of a few megabytes of minified
/// source: 64 MiB of memory, 1 MiB of stack and two seconds per call.
///
/// Loading a script costs far more memory than its text, because the engine
/// holds every function of it half-compiled until the whole script is read.
/// Measured on aarch64 macOS: real minified bundles of 1 to 6 MB needed 3.5
/// to 11.3 times their size, and the 2.6 MB script the tests generate, which
/// is made of many more small functions than real code, needs 44.2 MiB (17.8
/// times its size) and loads in about a third of a second in a debug build.
/// The default leaves that script 40 % of headroom.
impl Default for Limits {
    fn default() -> Self {
        Self {
            memory_bytes: 64 * 1024 * 1024,
            stack_bytes: 1024 * 1024,
            time_per_call: Duration::from_secs(2),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_bounded() {
        let limits = Limits::default();
        assert_eq!(limits.memory_bytes, 64 * 1024 * 1024);
        assert_eq!(limits.stack_bytes, 1024 * 1024);
        assert_eq!(limits.time_per_call, Duration::from_secs(2));
    }

    #[test]
    fn zero_never_reaches_the_engine_as_unlimited() {
        let limits = Limits {
            memory_bytes: 0,
            stack_bytes: 0,
            time_per_call: Duration::ZERO,
        };
        assert_eq!(limits.engine_memory_bytes(), 1);
        assert_eq!(limits.engine_stack_bytes(), 1);
    }

    #[test]
    fn an_oversized_stack_is_lowered_to_what_the_engine_checks() {
        let limits = Limits {
            stack_bytes: usize::MAX,
            ..Limits::default()
        };
        assert_eq!(limits.engine_stack_bytes(), MAX_STACK_BYTES);
    }
}
