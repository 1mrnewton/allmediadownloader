//! What can go wrong when a script runs.

use std::error::Error;
use std::fmt;

/// Why an [`eval`](crate::Sandbox::eval), [`run`](crate::Sandbox::run) or
/// [`call`](crate::Sandbox::call) did not return a value.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum JsError {
    /// The engine raised a `SyntaxError` while a script was being loaded.
    ///
    /// Almost always this means the source text is not valid JavaScript. It
    /// is also what a script gets reported as when it raises a `SyntaxError`
    /// of its own while loading, for example by handing broken text to
    /// `JSON.parse` or `eval`; `stack` then shows where. And in rare cases
    /// it is what running out of memory in the middle of reading a large
    /// script looks like; see [`MemoryLimit`](Self::MemoryLimit).
    Syntax {
        /// What the engine could not parse.
        message: String,
        /// Where: for source that did not parse, one line with the line and
        /// column (`at eval_script:3:12`).
        stack: String,
    },
    /// The script threw and did not catch it. Running out of stack in a
    /// runaway recursion arrives here too, as the language's own
    /// `RangeError`.
    ///
    /// The script chooses all three texts. They are cut to 256 bytes for the
    /// name and 8 KiB each for message and stack.
    ///
    /// Reading them converts nothing, so no `toString` or `valueOf` of the
    /// script's is called: a text that is not a string is left empty. A
    /// getter the script defined for `name`, `message` or `stack` does run,
    /// though, on an error, on any other thrown object and behind a thrown
    /// proxy. It runs inside the same call and under the same limits: one
    /// that runs out of time or memory ends the call with
    /// [`TimeLimit`](Self::TimeLimit) or [`MemoryLimit`](Self::MemoryLimit),
    /// and one that throws leaves its text empty.
    Exception {
        /// The error's `name`, such as `TypeError`. Empty when the thrown
        /// value was not an `Error` object.
        name: String,
        /// The error's `message`. For a thrown string or number, its text.
        message: String,
        /// The error's `stack`: one line per function, innermost first. Empty
        /// when there is none.
        stack: String,
    },
    /// The call ran longer than [`Limits::time_per_call`](crate::Limits) and
    /// was stopped. The sandbox is poisoned.
    TimeLimit,
    /// The script asked for more memory than
    /// [`Limits::memory_bytes`](crate::Limits) and that ended the call, or
    /// its result could not be copied out within the limit. The sandbox is
    /// poisoned.
    ///
    /// This is how the memory bound ends a script that is not written to
    /// break it: one that is larger than the limit allows, or that fills an
    /// array, an object or a string without end. It is not a promise about
    /// every script. Three things are outside it.
    ///
    /// **A script written to exhaust memory can end the process instead.**
    /// The engine does not recover from running out of memory in every
    /// place. A script that calls `bind` with four thousand arguments in a
    /// loop, keeping each result, runs out halfway through making a bound
    /// function; the engine then reads a null pointer and the process dies
    /// with a segmentation fault. No error is returned, this one included.
    /// The script is kept in `tests/known_abort.rs`.
    ///
    /// **A script can sometimes catch running out and carry on**, inside the
    /// same limit:
    ///
    /// - `try`/`catch` does not see the engine's out-of-memory error, but a
    ///   promise does: thrown inside a promise's function, the error becomes
    ///   a rejection, and a script that handles the rejection goes on. Only
    ///   a rejection of this kind that nobody has handled when the call ends
    ///   is reported as this error.
    /// - When memory is so full that the engine cannot even build its error
    ///   object, it throws a bare `null` instead, and `catch` takes that
    ///   like any other value.
    ///
    /// A call that goes on after that returns whatever the script makes of
    /// it, and the sandbox is not poisoned. So this error says that running
    /// out of memory ended a call; its absence does not say that no script
    /// ever ran out.
    ///
    /// **Running out while a script is being read can look like a syntax
    /// error.** When the request the engine cannot meet is the one for more
    /// room for compiled code, its parser goes on for a moment with what it
    /// has and may report [`Syntax`](Self::Syntax) for source that is valid.
    /// Measured with the 2.6 MB script of `tests/large_script.rs`: one limit
    /// in 330 between 96 KiB and 44 MiB. Nothing of the script has run then,
    /// and the sandbox stays usable.
    ///
    /// The other way round, a script can look as if it ran out: an uncaught
    /// `null`, and an uncaught `InternalError` without a message of its own,
    /// are what the engine throws when memory is nearly gone, so a script
    /// that really executes `throw null` or `throw new InternalError()` is
    /// reported as this error too. So is a script that leaves a promise
    /// rejected with `null` or with an `InternalError` unhandled when the
    /// call ends; there the error's message is not looked at, so the
    /// engine's "string too long" counts as well.
    MemoryLimit,
    /// A value cannot cross the boundary: a function, a symbol, a big
    /// integer, a promise, a proxy, a string with half a surrogate pair, or
    /// something nested more than 128 levels deep (which is also how an
    /// object that contains itself ends).
    Conversion(String),
    /// [`call`](crate::Sandbox::call) was given a name that is not a plain
    /// identifier, or that does not name a function in the sandbox.
    NotAFunction(String),
    /// An earlier call hit the time or memory limit, or the sandbox's thread
    /// stopped unexpectedly. The engine is gone; this sandbox will not run
    /// anything again. Create a new one.
    Poisoned,
}

impl JsError {
    /// True for the two errors that poison a sandbox: the time limit and the
    /// memory limit.
    #[must_use]
    pub fn is_limit(&self) -> bool {
        matches!(self, JsError::TimeLimit | JsError::MemoryLimit)
    }
}

impl fmt::Display for JsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            JsError::Syntax { message, stack } => {
                write!(f, "syntax error: {message}")?;
                match stack.lines().next().map(str::trim) {
                    Some(place) if !place.is_empty() => write!(f, " ({place})"),
                    _ => Ok(()),
                }
            }
            JsError::Exception { name, message, .. } => {
                if name.is_empty() {
                    write!(f, "the script threw: {message}")
                } else if message.is_empty() {
                    write!(f, "the script threw {name}")
                } else {
                    write!(f, "the script threw {name}: {message}")
                }
            }
            JsError::TimeLimit => f.write_str("the script ran past its time limit and was stopped"),
            JsError::MemoryLimit => f.write_str("the script went over its memory limit"),
            JsError::Conversion(reason) => write!(f, "a value cannot be converted: {reason}"),
            JsError::NotAFunction(name) => write!(f, "`{name}` is not a function in the sandbox"),
            JsError::Poisoned => {
                f.write_str("the sandbox hit a limit earlier and cannot run anything again")
            }
        }
    }
}

impl Error for JsError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_syntax_error_names_the_place() {
        let error = JsError::Syntax {
            message: "function name expected".to_owned(),
            stack: "    at eval_script:3:12\n".to_owned(),
        };
        assert_eq!(
            error.to_string(),
            "syntax error: function name expected (at eval_script:3:12)"
        );
    }

    #[test]
    fn a_syntax_error_without_a_place_is_still_readable() {
        let error = JsError::Syntax {
            message: "bad".to_owned(),
            stack: String::new(),
        };
        assert_eq!(error.to_string(), "syntax error: bad");
    }

    #[test]
    fn an_exception_shows_its_name_and_message() {
        let named = JsError::Exception {
            name: "TypeError".to_owned(),
            message: "x is not a function".to_owned(),
            stack: String::new(),
        };
        assert_eq!(
            named.to_string(),
            "the script threw TypeError: x is not a function"
        );

        let bare = JsError::Exception {
            name: String::new(),
            message: "plain text".to_owned(),
            stack: String::new(),
        };
        assert_eq!(bare.to_string(), "the script threw: plain text");

        let silent = JsError::Exception {
            name: "Error".to_owned(),
            message: String::new(),
            stack: String::new(),
        };
        assert_eq!(silent.to_string(), "the script threw Error");
    }

    #[test]
    fn only_the_two_limits_count_as_limits() {
        assert!(JsError::TimeLimit.is_limit());
        assert!(JsError::MemoryLimit.is_limit());
        assert!(!JsError::Poisoned.is_limit());
        assert!(!JsError::Conversion(String::new()).is_limit());
        assert!(!JsError::NotAFunction(String::new()).is_limit());
    }

    #[test]
    fn every_kind_has_a_message() {
        for error in [
            JsError::TimeLimit,
            JsError::MemoryLimit,
            JsError::Conversion("a function".to_owned()),
            JsError::NotAFunction("decode".to_owned()),
            JsError::Poisoned,
        ] {
            assert!(!error.to_string().is_empty());
        }
    }
}
