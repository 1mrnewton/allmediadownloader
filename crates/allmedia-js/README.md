# allmedia-js

An in-process JavaScript sandbox for running a site's own scripts from Rust.

Some sites hand out a piece of JavaScript that has to be run to work out a
value. This crate runs it with the JavaScript language and nothing else,
inside bounds on memory, stack and time, and gives back plain data.

The engine runs inside the caller's process, and what the crate promises is
what such an engine can keep:

- A script has no file, network, process, environment or module access.
- The caller's time bound holds always, and so does the stack bound.
- The memory bound holds for a script that is not written to break it.
- Two sandboxes share nothing.

It has two limits, stated in full under "Where the guarantees end":

- **A script written to exhaust memory can end the whole process.**
- **Some built-ins cannot be interrupted**: the caller is released on time,
  but the sandbox's thread runs on.

So it is for scripts whose source the caller has a reason to rely on. In All
Media Downloader that is a site's own player code, fetched from that site
over TLS, and later modules signed by the maintainer. It is not the place for
a script from somebody who wants to harm the program around it.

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

**A script reaches nothing outside the engine.** Its global object holds the
language's standard built-ins (`Object`, `Array`, `String`, `Math`, `JSON`,
`RegExp`, `Map`, `Promise`, typed arrays and the rest) and nothing a host
would add. There is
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

**Memory is bounded for a script that is not written to break the bound**
(`Limits::memory_bytes`, 64 MiB by default), by the engine's allocator. A
script that needs more, because it is larger than expected or because an
array, an object or a string in it grows without end, is stopped with
`JsError::MemoryLimit`, and the process carries on. The tests run such
scripts under a thousand limits a few hundred bytes apart, and a generated
script of 2.6 MB under limits too small for it. A result copied back to Rust
may not be larger than the same limit. What this does not cover is the first
thing under "Where the guarantees end".

**Stack is bounded** (`Limits::stack_bytes`, 1 MiB by default). Runaway
recursion ends in the language's own `RangeError`, which the script may catch;
either way the sandbox stays usable. The limit holds whatever thread the
caller is on, because the engine runs on a thread created for it.

**Time is bounded for the caller, always** (`Limits::time_per_call`, 2 s by
default). A call returns `JsError::TimeLimit` no later than half as long again
as the limit (at least 50 ms, at most one second) after the limit. Endless
loops, endless recursion, runaway regular expressions and promise chains that
never end are stopped by the engine at the limit. This is the design as
decided: the caller's bound is the promise, and what the engine cannot stop
is the second thing under "Where the guarantees end".

**Two sandboxes share nothing**: not globals, not changes to built-in objects,
not memory allowances.

**After a limit, a sandbox is poisoned.** A script stopped at the time or
memory limit was cut off somewhere in the middle, so its engine is thrown away
and every later call returns `JsError::Poisoned`. Create a new sandbox. Every
other error, including a script's own exception, a syntax error and a stack
overflow, leaves the sandbox usable.

## Where the guarantees end

The first two are the crate's limits. Both come from running a C engine
inside the caller's process, and both would go away if the engine ran in a
child process that is killed at the deadline. This crate does not do that;
it is the hardening to add before running scripts from any other kind of
source.

**A script written to exhaust memory can end the whole process.** The engine
is told how much it may allocate, and in most places it handles a refused
request properly. Not in all of them. This one line, with the default limits
and nothing but the public API, ends the process with a segmentation fault:

```js
function z(){}var bound=new Function('z','return z.bind(z,'+'0,'.repeat(4000)+'0)');for(var keep=null;;)keep=[bound(z),keep]
```

Each turn makes a bound function with four thousand arguments and keeps it.
When memory is full, the engine has made the function object but gets no
room for the arguments; it frees the object again, and the code that frees
it reads a pointer that was never set. No `JsError` comes back, because
nothing comes back. The script is kept as an ignored test
(`tests/known_abort.rs`) so that an update of the engine can be checked
against it. It is one case of a kind, not the only one, and the crate does
not try to close them one at a time.

**Some built-ins cannot be interrupted.** The engine looks at the clock once
in every 10,000 loop turns and function calls and inside most long-running
built-ins, but a few do all their work without looking: searching a large
string for a large piece of text (`indexOf`, `includes`, `split`, `replace`),
sorting a large typed array, turning a large big integer into text. For
example:

```js
var hay = 'a'.repeat(1600000); hay.indexOf('a'.repeat(800000) + 'b')
```

That one search takes eleven seconds (0.7 s at a quarter of the size: the
time grows with the square of the data). The caller still gets
`JsError::TimeLimit` on time, but a thread cannot be stopped from outside, so
the sandbox's thread keeps one processor core busy, and up to `memory_bytes`
of memory, until the script ends by itself. A script built for it can go on
for hours within the default memory (worked out from those two measurements,
not run to the end). `Sandbox::runaway_threads()` says how many such threads
the process has; a program can stop creating sandboxes while it is not zero.
A lower `memory_bytes` shortens the worst case.

**It is not a defence against a bug in the engine.** The engine is QuickJS
(the quickjs-ng line), an interpreter written in C. The sandbox is made of
that interpreter's own rules. A script that exploits a memory-safety bug in it
is outside what this crate can promise.

**Running out of memory while a large script is read can look like a syntax
error.** When the request the engine cannot meet is the one for more room for
compiled code, its parser goes on for a moment with what it has and may
report `JsError::Syntax` for source that is valid. Measured with the
generated 2.6 MB script: one memory limit in 330 between 96 KiB and 44 MiB;
the other 329 gave `JsError::MemoryLimit`. Nothing of the script has run
then, and the sandbox stays usable. A syntax error from a large script under
a limit close to what it needs is worth one more try with more memory.

**A script can sometimes catch running out of memory and carry on.** The
engine's out-of-memory error passes `try`/`catch` untouched, but there are two
ways around that. Thrown inside a promise's function, it becomes a rejection,
and a script that handles the rejection goes on. And when memory is so full
that the engine cannot build its error object, it throws a bare `null`, which
`catch` takes like any other value. A script that does this goes on inside the
same memory bound, the call returns what the script makes of it, and the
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

## Choosing limits

`Limits::default()` is the preset for a site's player code, a script of a few
megabytes of minified source: 64 MiB of memory, 1 MiB of stack, 2 s per call.

Loading a script costs far more memory than its text, because the engine
holds every function of it half-compiled until the whole script is read.
Measured on aarch64 macOS, as the smallest limit under which the script
loads:

| Script | Source | Memory to load it | Times the source |
|---|---|---|---|
| Generated, many small functions (`tests/large_script.rs`) | 2.6 MB | 44.2 MiB | 17.8 |
| Six real minified bundles (application and library code) | 1.1 to 5.7 MB | 4.0 to 62.1 MiB | 3.5 to 11.3 |

For the real bundles the figure is what compiling them takes; most of them
stop at their first lines for want of the host they were written for. The
generated script is the harder case on purpose, and the default leaves it
45 % of headroom. Real code at the measured rates needs 8 to 27 MiB for
2.5 MB of source. Loading the generated script takes 0.1 s in a release build
and 0.35 s in a debug build; a call into every one of its 3,062 modules takes
1 ms and 4 ms. The measurement is an ignored test:

```text
cargo test -p allmedia-js --test large_script -- --ignored --nocapture measure
```

Under a limit too small for it, such a script ends in `JsError::MemoryLimit`
(or, rarely, in the syntax error described above) and the process carries
on. For small scripts, set `memory_bytes` lower: it bounds what a mistake can
cost, and how long a runaway thread can last.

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
