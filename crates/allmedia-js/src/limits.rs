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
    /// than this either.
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
    /// The engine checks the clock at every loop turn and function call and
    /// inside most of its long-running built-ins, and a script stopped that
    /// way is stopped for good. A few built-ins do their whole work without
    /// looking at the clock; searching a very large string for a very large
    /// piece of text is one. A script inside such an operation cannot be
    /// stopped. The caller still gets [`JsError::TimeLimit`](crate::JsError)
    /// in time, at most half as long again as the limit (and never more than
    /// a second) after it, but the sandbox's thread keeps a processor core
    /// busy until the operation ends by itself, which is bounded only by how
    /// much data `memory_bytes` lets the script build.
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

/// Room for the small scripts this crate is for, with a wide margin: 32 MiB
/// of memory, 1 MiB of stack and two seconds per call.
impl Default for Limits {
    fn default() -> Self {
        Self {
            memory_bytes: 32 * 1024 * 1024,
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
        assert_eq!(limits.memory_bytes, 32 * 1024 * 1024);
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
