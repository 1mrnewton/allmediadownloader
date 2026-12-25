//! A sandboxed JavaScript runtime for running small untrusted scripts.
//!
//! Some sites hand out a piece of JavaScript that has to be run to work out
//! a value, and that script cannot be trusted. A [`Sandbox`] runs it with
//! the JavaScript language and nothing else: no file system, no network, no
//! process, no modules, and bounds on memory, stack and time ([`Limits`]).
//!
//! ```
//! use allmedia_js::{Limits, Sandbox, Value};
//!
//! # fn main() -> Result<(), allmedia_js::JsError> {
//! let mut sandbox = Sandbox::new(Limits::default())?;
//!
//! // Load a script. Its globals stay for later calls.
//! sandbox.run("function shout(text, times) { return text.toUpperCase().repeat(times); }")?;
//!
//! // Call one of its functions with plain values.
//! let result = sandbox.call("shout", &[Value::from("ab"), Value::from(2)])?;
//! assert_eq!(result, Value::from("ABAB"));
//!
//! // Or evaluate an expression.
//! assert_eq!(sandbox.eval("[1, 2, 3].map(function (n) { return n * n; })")?,
//!            Value::Array(vec![Value::from(1), Value::from(4), Value::from(9)]));
//! # Ok(())
//! # }
//! ```
//!
//! # The API blocks
//!
//! There is no async here. [`Sandbox::eval`], [`Sandbox::run`] and
//! [`Sandbox::call`] return when the script is done or a limit stops it, so
//! from async code they belong on a blocking thread (`spawn_blocking` or the
//! like), never on the executor.
//!
//! # What a script can and cannot do
//!
//! A script sees the standard built-in objects of the language (`Object`,
//! `Array`, `String`, `Math`, `JSON`, `RegExp`, `Map`, `Promise`, typed
//! arrays and so on) and nothing a host would add: no `require`, no
//! `import`, no `fetch`, no `console`, no timers, no `process`. What it can
//! learn about the machine is the clock and the time zone, through `Date`,
//! which is part of the language and which scripts commonly need; the crate
//! adds nothing to what the language itself shows.
//!
//! Three limits bound what a script can use. Memory and stack are enforced
//! by the engine. Time is enforced for the caller without exception, and
//! for the script itself as far as the engine can interrupt it; the docs of
//! [`Limits::time_per_call`] say exactly where that ends.
//!
//! After [`JsError::TimeLimit`] or [`JsError::MemoryLimit`] a sandbox is
//! poisoned and answers every call with [`JsError::Poisoned`]; create a new
//! one. Other errors leave it usable.
//!
//! This is a barrier made of an interpreter's own rules. It is not a
//! defence against a bug in the engine itself: a script that can corrupt the
//! engine's memory is outside what this crate can promise.
//!
//! # Values
//!
//! [`Value`] is what crosses the boundary, by copy, in both directions:
//! undefined, null, booleans, numbers (always `f64`), strings, arrays and
//! plain objects. Functions, symbols, big integers, promises and proxies do
//! not cross; a script should turn what it wants to return into plain data.

mod convert;
mod engine;
mod error;
mod limits;
mod sandbox;
mod value;

pub use error::JsError;
pub use limits::Limits;
pub use sandbox::Sandbox;
pub use value::Value;
