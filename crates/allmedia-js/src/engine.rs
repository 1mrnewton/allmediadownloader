//! The engine: one JavaScript runtime and one set of globals, bounded.
//!
//! Everything here stays on one thread; the engine cannot be moved to
//! another. [`Sandbox`](crate::Sandbox) gives it a thread of its own.

use std::cell::Cell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use rquickjs::atom::PredefinedAtom;
use rquickjs::context::EvalOptions;
use rquickjs::context::intrinsic;
use rquickjs::function::Args;
use rquickjs::{Context, Ctx, Runtime, Type};

use crate::convert::{self, Budget, Failure, Unreadable};
use crate::{JsError, Limits, Value};

/// The parts of the language a script gets, and nothing else: no `std` or
/// `os` module, no `performance`, no `console`, no timers, no module loader.
type Globals = (
    intrinsic::Eval,
    intrinsic::Date,
    intrinsic::RegExpCompiler,
    intrinsic::RegExp,
    intrinsic::Json,
    intrinsic::Proxy,
    intrinsic::MapSet,
    intrinsic::TypedArrays,
    intrinsic::Promise,
    intrinsic::WeakRef,
);

/// The longest time a call is ever given, whatever the limits say. It only
/// matters for a `time_per_call` too large to add to the clock.
pub(crate) const LONGEST_CALL: Duration = Duration::from_secs(24 * 60 * 60);

/// The clock a running call is measured against. The engine asks it,
/// through its interrupt hook, whether to go on.
#[derive(Default)]
pub(crate) struct Watch {
    deadline: Cell<Option<Instant>>,
    ran_out: Cell<bool>,
}

impl Watch {
    /// Starts timing a call that may take `allowance`.
    fn start(&self, allowance: Duration) {
        let now = Instant::now();
        let deadline = now
            .checked_add(allowance)
            .or_else(|| now.checked_add(LONGEST_CALL));
        self.deadline.set(deadline);
        self.ran_out.set(false);
    }

    /// Ends the call. The hook lets everything pass until the next start.
    fn stop(&self) {
        self.deadline.set(None);
    }

    /// True once the running call has used up its time. From then on it
    /// stays true until the next call starts.
    pub(crate) fn out_of_time(&self) -> bool {
        if self.ran_out.get() {
            return true;
        }
        match self.deadline.get() {
            Some(deadline) if Instant::now() >= deadline => {
                self.ran_out.set(true);
                true
            }
            _ => false,
        }
    }

    /// True if the running call was found out of time at any point.
    fn ran_out(&self) -> bool {
        self.ran_out.get()
    }
}

/// One JavaScript engine with its limits set. The context keeps its runtime
/// alive, and the runtime keeps the hooks that read `watch` and count
/// `lost_failures`.
pub(crate) struct Engine {
    context: Context,
    watch: Rc<Watch>,
    /// How many promises are rejected with a failure of the engine's own
    /// (see [`convert::engine_gave_up`]) while no script handles them.
    lost_failures: Rc<Cell<usize>>,
    limits: Limits,
}

/// Whether a script is being loaded or a function called. Only loading a
/// script can end in [`JsError::Syntax`].
#[derive(Clone, Copy, PartialEq, Eq)]
enum Step {
    Load,
    Call,
}

impl Engine {
    /// Creates an engine with only the language's own globals.
    ///
    /// Fails with [`JsError::MemoryLimit`] when the engine itself cannot be
    /// allocated, which only happens when the whole process is out of memory.
    pub(crate) fn new(limits: Limits) -> Result<Self, JsError> {
        let runtime = Runtime::new().map_err(|_| JsError::MemoryLimit)?;
        // The built-in objects are created before the memory limit applies:
        // that code is the engine's own, and it does not expect to run out.
        let context = Context::custom::<Globals>(&runtime).map_err(|_| JsError::MemoryLimit)?;
        context
            .with(|ctx| remove_stack_trace_settings(&ctx))
            .map_err(|_| JsError::MemoryLimit)?;
        runtime.set_memory_limit(limits.engine_memory_bytes());
        runtime.set_max_stack_size(limits.engine_stack_bytes());
        // The engine calls this hook at every loop turn and function call,
        // and inside most of its long-running built-ins. Answering `true`
        // makes it unwind with an error no script can catch.
        let watch = Rc::new(Watch::default());
        let hook_watch = Rc::clone(&watch);
        runtime.set_interrupt_handler(Some(Box::new(move || hook_watch.out_of_time())));
        // Inside a promise the engine's failures do not end the call: they
        // become the rejection of a promise, and when nobody handles that
        // promise they would vanish. The engine reports every rejection
        // without a handler here, and reports it again if a handler is
        // attached later, so the count is of failures nobody has seen.
        let lost_failures = Rc::new(Cell::new(0_usize));
        let counter = Rc::clone(&lost_failures);
        runtime.set_host_promise_rejection_tracker(Some(Box::new(
            move |_ctx, _promise, reason, is_handled| {
                if convert::engine_gave_up(&reason) {
                    let lost = counter.get();
                    counter.set(if is_handled {
                        lost.saturating_sub(1)
                    } else {
                        lost.saturating_add(1)
                    });
                }
            },
        )));
        Ok(Self {
            context,
            watch,
            lost_failures,
            limits,
        })
    }

    /// Runs `source` as a global script and copies out its last value.
    pub(crate) fn eval(&self, source: &str) -> Result<Value, JsError> {
        let size_limit = self.limits.memory_bytes;
        self.enter(Step::Load, |ctx, watch| {
            let last = evaluate(ctx, source)?;
            convert::from_js(&last, &mut Budget::new(size_limit, watch))
        })
    }

    /// Runs `source` as a global script and throws its last value away.
    pub(crate) fn run(&self, source: &str) -> Result<(), JsError> {
        self.enter(Step::Load, |ctx, _| evaluate(ctx, source).map(drop))
    }

    /// Calls the function `name` refers to in the script's global scope
    /// with `arguments` and copies out what it returns.
    pub(crate) fn call(&self, name: &str, arguments: &[Value]) -> Result<Value, JsError> {
        // The name is looked up by evaluating it, so it must be nothing but
        // a name.
        if !is_plain_identifier(name) {
            return Err(JsError::NotAFunction(name.to_owned()));
        }
        let size_limit = self.limits.memory_bytes;
        self.enter(Step::Call, |ctx, watch| {
            let function = find_function(ctx, name)?;
            let mut list = Args::new(ctx.clone(), arguments.len());
            for argument in arguments {
                list.push_arg(convert::to_js(ctx, argument)?)?;
            }
            let returned: rquickjs::Value<'_> = list.apply(&function)?;
            convert::from_js(&returned, &mut Budget::new(size_limit, watch))
        })
    }

    /// Runs `body` inside the engine and turns what went wrong, if anything,
    /// into a [`JsError`].
    fn enter<T>(
        &self,
        step: Step,
        body: impl FnOnce(&Ctx<'_>, &Watch) -> Result<T, Failure>,
    ) -> Result<T, JsError> {
        let watch = &self.watch;
        watch.start(self.limits.time_per_call);
        let outcome = self.context.with(|ctx| {
            let mut outcome = body(&ctx, watch).map_err(|failure| explain(&ctx, failure, step));
            // The callbacks the script queued run once it is done, as they
            // would in a browser, also when it ended by throwing.
            if !outcome.as_ref().is_err_and(JsError::is_limit) && run_queued_callbacks(&ctx, watch)
            {
                outcome = Err(JsError::MemoryLimit);
            }
            // A failure of the engine's own that ended up as the rejection
            // of a promise nobody handles is as uncaught as one that ended
            // the script.
            if self.lost_failures.get() > 0 {
                outcome = Err(JsError::MemoryLimit);
            }
            // Where the engine queues a promise callback it does not check
            // that there was memory for it: the callback is dropped and the
            // error it raised stays behind in the context, belonging to
            // nobody. Everything this call threw has been taken out by now,
            // so whatever is still there is such a leftover.
            let left_behind = ctx.catch();
            if left_behind.type_of() != Type::Uninitialized && is_out_of_memory(&left_behind) {
                outcome = Err(JsError::MemoryLimit);
            }
            // An interrupted call is out of time whatever it seemed to
            // return: something in it was cut short.
            if watch.ran_out() {
                Err(JsError::TimeLimit)
            } else {
                outcome
            }
        });
        watch.stop();
        outcome
    }
}

/// Takes `Error.prepareStackTrace` and `Error.stackTraceLimit` away before
/// any script runs.
///
/// Neither is part of the language. Both are accessors that store what a
/// script assigns inside the engine, where the engine reads it back with
/// every error it builds a stack for, its own out-of-memory error included.
///
/// A function stored in `prepareStackTrace` is called with each such error
/// before the error reaches anyone. A script could use it to give the
/// out-of-memory error another message and have it reported as an ordinary
/// exception.
///
/// `stackTraceLimit` is worse. Its setter overwrites the value stored before
/// without letting go of it. An object or function left behind that way is
/// still alive when the engine is freed, the engine checks that nothing is,
/// and the check failing aborts the whole process; a string left behind is
/// never given back. And the engine turns the stored value into a number
/// each time, which runs the `valueOf` of an object stored there in the
/// middle of building the error.
///
/// With the accessors gone the engine keeps its own values, no hook and ten
/// stack lines, and an assignment to either name only makes an ordinary
/// property the engine never reads.
fn remove_stack_trace_settings(ctx: &Ctx<'_>) -> rquickjs::Result<()> {
    let error: rquickjs::Object<'_> = ctx.globals().get(PredefinedAtom::Error)?;
    error.remove("prepareStackTrace")?;
    error.remove("stackTraceLimit")
}

/// Runs the promise callbacks and microtasks waiting in the queue, and the
/// ones those queue in turn, until none are left or the time is up. Returns
/// true if one of them ran the engine out of memory.
///
/// A callback that throws is like a rejected promise nobody handles: it is
/// nobody's error, so the rest still run.
fn run_queued_callbacks(ctx: &Ctx<'_>, watch: &Watch) -> bool {
    while !watch.out_of_time() {
        match ctx.drain_jobs() {
            Ok(()) => break,
            Err(failed) => {
                if failed
                    .into_value(ctx)
                    .is_ok_and(|thrown| is_out_of_memory(&thrown))
                {
                    return true;
                }
            }
        }
    }
    false
}

/// The longest function name `call` accepts.
const LONGEST_NAME: usize = 256;

/// True for an ASCII identifier: a letter, `_` or `$`, then letters, digits,
/// `_` or `$`.
fn is_plain_identifier(name: &str) -> bool {
    let mut characters = name.chars();
    let starts_well = characters
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic() || first == '_' || first == '$');
    starts_well
        && name.len() <= LONGEST_NAME
        && characters.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '$')
}

/// Finds the function a name refers to at the top level of the script.
///
/// The name is evaluated rather than read off the global object, because
/// `let`, `const` and `class` at the top level of a script make names that
/// are not properties of the global object.
fn find_function<'js>(ctx: &Ctx<'js>, name: &str) -> Result<rquickjs::Function<'js>, Failure> {
    let not_a_function = || Failure::NotAFunction(name.to_owned());
    match evaluate(ctx, name) {
        Ok(found) => found.into_function().ok_or_else(not_a_function),
        // Most likely the name is not defined. Whatever was thrown, it is not
        // the caller's function failing, so it is not reported as one.
        Err(Failure::Engine(rquickjs::Error::Exception)) => {
            if is_out_of_memory(&ctx.catch()) {
                Err(Failure::OutOfMemory)
            } else {
                Err(not_a_function())
            }
        }
        Err(other) => Err(other),
    }
}

/// Evaluates `source` as a global script.
fn evaluate<'js>(ctx: &Ctx<'js>, source: &str) -> Result<rquickjs::Value<'js>, Failure> {
    let mut options = EvalOptions::default();
    options.global = true;
    options.strict = false;
    Ok(ctx.eval_with_options(source, options)?)
}

/// Turns a failure into the error the caller sees.
fn explain(ctx: &Ctx<'_>, failure: Failure, step: Step) -> JsError {
    match failure {
        Failure::Conversion(reason) => JsError::Conversion(reason),
        Failure::OutOfMemory => JsError::MemoryLimit,
        Failure::OutOfTime => JsError::TimeLimit,
        Failure::NotAFunction(name) => JsError::NotAFunction(name),
        Failure::Engine(rquickjs::Error::Exception) => explain_thrown(ctx, step),
        Failure::Engine(rquickjs::Error::Allocation) => JsError::MemoryLimit,
        Failure::Engine(other) => {
            // An error of the bindings' own can sit on top of something the
            // engine threw. Copying a string out is the case that matters:
            // the engine first writes it out as UTF-8 in its own memory, and
            // when there is no room the bindings only say "unknown error".
            let left_behind = ctx.catch();
            if left_behind.type_of() != Type::Uninitialized && is_out_of_memory(&left_behind) {
                JsError::MemoryLimit
            } else {
                JsError::Conversion(other.to_string())
            }
        }
    }
}

/// The most text kept of an error's message and of its stack, in bytes. The
/// script chooses these texts and the caller is going to log or show them.
const LONGEST_ERROR_TEXT: usize = 8 * 1024;

/// The most text kept of an error's name, in bytes.
const LONGEST_ERROR_NAME: usize = 256;

/// Describes the value a script threw.
///
/// Reading the texts of the value runs the getters the script may have
/// defined for them. That is still the script running: a getter that uses up
/// the memory ends the call with [`JsError::MemoryLimit`] like any other
/// code, and one that runs out of time is seen by the caller of this
/// function, which looks at the clock afterwards.
fn explain_thrown(ctx: &Ctx<'_>, step: Step) -> JsError {
    let thrown = ctx.catch();
    if is_out_of_memory(&thrown) {
        return JsError::MemoryLimit;
    }
    describe_thrown(&thrown, step).unwrap_or(JsError::MemoryLimit)
}

/// The error for a thrown value, or `None` when the engine gave up while
/// the value's texts were being read.
fn describe_thrown(thrown: &rquickjs::Value<'_>, step: Step) -> Option<JsError> {
    let error = match thrown.as_object() {
        Some(object) if thrown.is_error() => {
            let name = thrown_text(object, "name", LONGEST_ERROR_NAME)?.unwrap_or_default();
            let message = thrown_text(object, "message", LONGEST_ERROR_TEXT)?.unwrap_or_default();
            let stack = thrown_text(object, "stack", LONGEST_ERROR_TEXT)?.unwrap_or_default();
            if step == Step::Load && name == "SyntaxError" {
                JsError::Syntax { message, stack }
            } else {
                JsError::Exception {
                    name,
                    message,
                    stack,
                }
            }
        }
        _ => JsError::Exception {
            name: String::new(),
            message: describe_thrown_value(thrown)?,
            stack: String::new(),
        },
    };
    Some(error)
}

/// One text of a thrown value. The outer `None` means the engine gave up
/// while it was being read; the inner one that there is no such text, or
/// that the script's own getter for it threw.
fn thrown_text(object: &rquickjs::Object<'_>, key: &str, longest: usize) -> Option<Option<String>> {
    match convert::string_property(object, key, longest) {
        Ok(text) => Some(text),
        Err(Unreadable::Threw) => Some(None),
        Err(Unreadable::EngineGaveUp) => None,
    }
}

/// True when a thrown value is the engine saying it ran out of memory.
///
/// How the engine says it depends on how much room is left. Normally it
/// throws an `InternalError` with the message "out of memory", marked so
/// that no script can catch it. With less room it builds that error but not
/// its message. With none it throws a bare `null`, or fails with nothing
/// thrown at all.
///
/// So an error no script can catch is out of memory unless it says, in a
/// message of its own, that it is about something else, as the engine's
/// "string too long" does. A script that executes `throw null` or
/// `throw new InternalError()` itself looks exactly the same from here and
/// is counted as out of memory too.
fn is_out_of_memory(thrown: &rquickjs::Value<'_>) -> bool {
    match thrown.type_of() {
        Type::Null | Type::Uninitialized => true,
        _ if thrown.is_uncatchable_error() => !is_about_something_else(thrown),
        _ => false,
    }
}

/// True when an error has a message of its own that can be read and that
/// does not speak of memory.
///
/// A message found on the prototype does not count: that is what an error
/// built without one shows, and a script can put any text there beforehand.
fn is_about_something_else(error: &rquickjs::Value<'_>) -> bool {
    let Some(object) = error.as_object() else {
        return false;
    };
    convert::has_own_property(object, PredefinedAtom::Message) == Some(true)
        && convert::string_property(object, "message", LONGEST_ERROR_TEXT)
            .is_ok_and(|message| message.is_some_and(|text| !text.starts_with("out of memory")))
}

/// A short text for a thrown value that is not an `Error` object, or `None`
/// when the engine gave up while the value's message was being read.
fn describe_thrown_value(thrown: &rquickjs::Value<'_>) -> Option<String> {
    let text = match thrown.type_of() {
        Type::String => thrown
            .as_string()
            .and_then(|text| text.to_string().ok())
            .map_or_else(
                || "a string that is not valid Unicode".to_owned(),
                |text| convert::clip(text, LONGEST_ERROR_TEXT),
            ),
        Type::Int | Type::Float => thrown
            .as_number()
            .map(|n| n.to_string())
            .unwrap_or_default(),
        Type::Bool => thrown.as_bool().map(|b| b.to_string()).unwrap_or_default(),
        Type::Undefined => "undefined".to_owned(),
        _ => {
            let message = match thrown.as_object() {
                Some(object) => thrown_text(object, "message", LONGEST_ERROR_TEXT)?,
                None => None,
            };
            message.unwrap_or_else(|| format!("a value of type {} was thrown", thrown.type_name()))
        }
    };
    Some(text)
}
