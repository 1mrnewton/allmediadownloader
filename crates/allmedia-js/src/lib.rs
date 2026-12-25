//! An in-process JavaScript sandbox for running a site's own scripts.
//!
//! Some sites hand out a piece of JavaScript that has to be run to work out
//! a value. A [`Sandbox`] runs it with the JavaScript language and nothing
//! else: no file system, no network, no process, no environment, no modules,
//! and bounds on memory, stack and time ([`Limits`]).
//!
//! The engine runs inside the caller's process, and that decides what the
//! crate can promise. It is built for scripts whose source the caller has a
//! reason to rely on, such as a site's player code fetched from that site
//! over TLS. It is not a place to run a script from somebody who wants to
//! harm the program around it: see "What it does not promise" below.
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
//! # What it promises
//!
//! - **No way out.** A script cannot open a file, reach the network, start a
//!   process, read the environment or load a module. None of that is in the
//!   engine as this crate builds it.
//! - **The caller's time bound, always.** A call returns no later than half
//!   as long again as [`Limits::time_per_call`] (at most one second) after
//!   the limit. This one has no exception.
//! - **The stack bound.** Runaway recursion ends in the language's own
//!   `RangeError`.
//! - **A memory bound for a script that is not written to break it.** A
//!   script that simply needs more than [`Limits::memory_bytes`], because it
//!   is larger than expected or loops where it should not, ends in
//!   [`JsError::MemoryLimit`] and the process carries on.
//! - **Two sandboxes share nothing.**
//!
//! After [`JsError::TimeLimit`] or [`JsError::MemoryLimit`] a sandbox is
//! poisoned and answers every call with [`JsError::Poisoned`]; create a new
//! one. Other errors leave it usable.
//!
//! # What it does not promise
//!
//! Both limits come from running a C engine inside the caller's process.
//! Running it in a child process that is killed at the deadline would lift
//! both; this crate does not do that.
//!
//! - **A script written to exhaust memory can end the whole process.** The
//!   engine does not recover from running out of memory in every place. One
//!   line is enough, with the default limits:
//!
//!   ```js
//!   function z(){}
//!   var bound=new Function('z','return z.bind(z,'+'0,'.repeat(4000)+'0)');
//!   for(var keep=null;;)keep=[bound(z),keep]
//!   ```
//!
//!   The engine runs out halfway through making a bound function and then
//!   reads a null pointer: the process dies with a segmentation fault, not
//!   with [`JsError::MemoryLimit`].
//! - **Some built-ins cannot be interrupted.** The engine looks at the clock
//!   between loop turns and function calls, not inside every built-in.
//!
//!   ```js
//!   var hay = 'a'.repeat(1600000); hay.indexOf('a'.repeat(800000) + 'b')
//!   ```
//!
//!   The caller gets [`JsError::TimeLimit`] on time, but the sandbox's
//!   thread stays in that one search for about eleven seconds, with a
//!   processor core and the script's memory, and nothing can stop it from
//!   outside. [`Sandbox::runaway_threads`] counts such threads.
//!
//! Nor is the crate a defence against a memory-safety bug in the engine
//! itself: the barrier is made of the interpreter's own rules.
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
