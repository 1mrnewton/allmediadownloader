# allmedia-js

A sandboxed JavaScript runtime for running small untrusted scripts from Rust.

Some sites hand out a piece of JavaScript that has to be run to work out a
value. That script cannot be trusted. This crate runs it with the JavaScript
language and nothing else, inside bounds on memory, stack and time, and gives
back plain data.

```rust
use allmedia_js::{Limits, Sandbox, Value};

fn main() -> Result<(), allmedia_js::JsError> {
    let mut sandbox = Sandbox::new(Limits::default())?;

    // Load a script. Its globals stay for later calls.
    sandbox.run("function swap(text) { var l = text.split(''); l.reverse(); return l.join(''); }")?;

    // Call one of its functions with plain values.
    let result = sandbox.call("swap", &[Value::from("abc")])?;
    assert_eq!(result, Value::from("cba"));
    Ok(())
}
```

`examples/call_function.rs` loads a script file and calls a function in it:

```text
cargo run -p allmedia-js --example call_function
```

## The API

- `Sandbox::new(Limits)` creates an engine with its own globals on its own
  thread. Creating one takes well under a millisecond.
- `eval(source)` runs a script and returns its last value.
- `run(source)` runs a script and ignores its last value: the way to load a
  script that defines functions.
- `call(name, &[Value])` calls a function a script defined at its top level.
- `Value` is undefined, null, a boolean, a number, a string, an array or an
  object (key and value pairs). Values are copied across the boundary; no
  engine type appears in the API.
- `JsError` tells apart a syntax error, an exception the script threw (name,
  message, stack), the time limit, the memory limit, a value that cannot be
  converted, a name that is not a function, and a poisoned sandbox.

The API is synchronous and blocks until the script is done or stopped. From
async code, call it on a blocking thread (`spawn_blocking` or the like).

## What the sandbox guarantees

**A script has no way out.** Its global object holds the language's standard
built-ins (`Object`, `Array`, `String`, `Math`, `JSON`, `RegExp`, `Map`,
`Promise`, typed arrays and the rest) and nothing a host would add. There is
no `require`, `import`, `fetch`, `XMLHttpRequest`, `process`, `console`, timer
or module loader; `import(...)` is refused and `import` statements do not
parse. The functions for files, processes and the operating system that the
engine's own command-line tool has are not compiled into this crate at all. A
test compares the global object against an exact list of names, so an engine
update cannot add one unnoticed. Two extensions of the engine are taken away,
both settings on `Error` that the engine reads back with every error it
builds, its own included. Through `Error.prepareStackTrace` a script would be
shown each of those errors first. `Error.stackTraceLimit` is removed because
the engine never lets go of a value stored there: replacing an object in it
and then freeing the engine aborted the whole process. Stacks keep the
engine's ten lines; a script that assigns to either name gets an ordinary
property that changes nothing. The names on `Error` are checked against an
exact list as well.

**The clock and the time zone are what a script can read of the machine.**
`Date` is part of the language and scripts commonly need it, so it is there,
and with it comes the machine's time zone: `getTimezoneOffset()` returns it
and the text of a date shows it. The crate hands a script nothing else: no
environment, no paths, no user or host name. What the language itself gives
away remains, such as the processor's byte order, which typed arrays show.

**Memory is bounded** (`Limits::memory_bytes`, 32 MiB by default) by the
engine's allocator: a script never holds more than that, and the host process
carries on whatever the script tries. A script that asks for more is stopped
with `JsError::MemoryLimit`, unless it manages to catch the failure itself
(see "Where the guarantees end"). A result copied back to Rust may not be
larger than the same limit.

**Stack is bounded** (`Limits::stack_bytes`, 1 MiB by default). Runaway
recursion ends in the language's own `RangeError`, which the script may catch;
either way the sandbox stays usable. The limit holds whatever thread the
caller is on, because the engine runs on a thread created for it.

**Time is bounded for the caller, always** (`Limits::time_per_call`, 2 s by
default). A call returns `JsError::TimeLimit` no later than half as long again
as the limit (at most one second) after the limit. Endless loops, endless
recursion, runaway regular expressions and promise chains that never end are
stopped by the engine at the limit.

**Two sandboxes share nothing**: not globals, not changes to built-in objects,
not memory allowances.

**After a limit, a sandbox is poisoned.** A script stopped at the time or
memory limit was cut off somewhere in the middle, so its engine is thrown away
and every later call returns `JsError::Poisoned`. Create a new sandbox. Every
other error, including a script's own exception, a syntax error and a stack
overflow, leaves the sandbox usable.

## Where the guarantees end

**It is not a defence against a bug in the engine.** The engine is QuickJS
(the quickjs-ng line), an interpreter written in C. The sandbox is made of
that interpreter's own rules. A script that exploits a memory-safety bug in it
is outside what this crate can promise; only running the engine in a separate,
restricted process would cover that, and this crate does not do it.

**The engine cannot interrupt every built-in operation.** It looks at the
clock once in every 10,000 loop turns and function calls and inside most
long-running built-ins, but a few do all their work without looking: searching
a large string for a large piece of text (`indexOf`, `includes`, `split`,
`replace`), sorting a large typed array, turning a large big integer into
text. A script built around those cannot be stopped from outside, because a
thread cannot be. The caller still gets `JsError::TimeLimit` on time, but the
sandbox's thread keeps one processor core busy, and up to `memory_bytes` of
memory, until the script ends by itself. For the string search the time grows
with the square of the data (measured: 0.7 s at 400,000 characters, 11 s at
1.6 million), so within the default 32 MiB a hostile script can go on for
hours. `Sandbox::runaway_threads()` says how many such threads the process
has; a program that runs scripts from many sources can stop creating
sandboxes while it is not zero. A lower `memory_bytes` shortens the worst
case.

**A script can sometimes catch running out of memory and carry on.** The
engine's out-of-memory error passes `try`/`catch` untouched, but there are two
ways around that. Thrown inside a promise's function, it becomes a rejection,
and a script that handles the rejection goes on. And when memory is so full
that the engine cannot build its error object, it throws a bare `null`, which
`catch` takes like any other value. A script that does this goes on inside the
same memory bound, the call returns whatever the script makes of it, and the
sandbox is not poisoned. A rejection of this kind that nobody has handled when
the call ends is not lost: the call returns `JsError::MemoryLimit`.
`JsError::MemoryLimit` says that running out ended a call; it does not promise
that a call which returned normally never ran out on the way.

**An uncaught `null` counts as the memory limit**, and so does an uncaught
`InternalError` without a message of its own. Those are what the engine throws
when memory is nearly gone, so a script that really executes `throw null` or
`throw new InternalError()` and does not catch it looks the same and is
reported as `JsError::MemoryLimit`. The same goes for a promise rejected with
`null` or with an `InternalError` and left unhandled when the call ends; there
the error's message is not looked at.

**No event loop.** Promise callbacks a script queues are run before the call
returns, under the same time limit. There are no timers, so nothing runs
between calls, and a promise cannot be returned as a value. An error a
callback throws, and a rejection nobody handles, are dropped as nobody's
error, except when it is the engine running out of memory: that ends the call
with `JsError::MemoryLimit`.

## Values in detail

- Numbers are always `f64`. `NaN`, the infinities and negative zero cross
  unchanged; whole numbers are exact up to 2^53 and lose precision beyond it,
  as they do inside a script.
- Strings must be valid Unicode. A JavaScript string holding half of a
  surrogate pair is refused, not repaired.
- Objects are copied as their own enumerable string-keyed properties. A
  `Date`, a `Map` or a regular expression has none and arrives empty; let the
  script turn those into strings or arrays.
- Functions, symbols, big integers, promises and proxies are refused with
  `JsError::Conversion`, and so is anything nested more than 128 levels deep,
  which is also how an object that contains itself ends.
- The name, message and stack of an exception are chosen by the script. They
  are cut to 256 bytes (name) and 8 KiB (message, stack). Reading them calls
  no `toString` or `valueOf`, but a getter the script defined for one of them
  does run, inside the same call and under the same limits.
- Text that is not plain ASCII is written out as UTF-8 inside the engine
  before it is handed over, so returning a large string needs that much room
  left under `memory_bytes`.

## Building

Plain `cargo build`. The engine is four C files compiled by the platform's C
compiler through the `cc` crate; there is no bindgen, CMake or system library
involved. Its bindings ship ready-made for x86_64 and aarch64 on Windows
(MSVC), Linux (GNU) and macOS.

Part of [All Media Downloader](https://github.com/1mrnewton/allmediadownloader).
Licensed under MIT or Apache-2.0, at your option.
