//! The sandbox: one engine, one set of globals, bounded.

use std::cell::Cell;
use std::fmt;
use std::rc::Rc;
use std::time::{Duration, Instant};

use rquickjs::context::EvalOptions;
use rquickjs::context::intrinsic;
use rquickjs::{Context, Ctx, Runtime, Type};

use crate::convert::{self, Budget, Failure};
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
const LONGEST_CALL: Duration = Duration::from_secs(24 * 60 * 60);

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

/// The engine behind a sandbox. The context is declared first so that it is
/// dropped before the runtime that owns its memory.
struct Engine {
    context: Context,
    runtime: Runtime,
    watch: Rc<Watch>,
}

/// An isolated JavaScript engine for running untrusted scripts.
pub struct Sandbox {
    engine: Engine,
    limits: Limits,
}

impl fmt::Debug for Sandbox {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Sandbox")
            .field("limits", &self.limits)
            .finish_non_exhaustive()
    }
}

/// Whether a script is being loaded or a function called. Only loading a
/// script can end in [`JsError::Syntax`].
#[derive(Clone, Copy, PartialEq, Eq)]
enum Step {
    Load,
}

impl Sandbox {
    /// Creates a sandbox with its own engine and its own globals.
    ///
    /// # Errors
    ///
    /// [`JsError::MemoryLimit`] when the engine itself cannot be allocated,
    /// which only happens when the whole process is out of memory.
    pub fn new(limits: Limits) -> Result<Self, JsError> {
        let runtime = Runtime::new().map_err(|_| JsError::MemoryLimit)?;
        // The built-in objects are created before the memory limit applies:
        // that code is the engine's own, and it does not expect to run out.
        let context = Context::custom::<Globals>(&runtime).map_err(|_| JsError::MemoryLimit)?;
        runtime.set_memory_limit(limits.engine_memory_bytes());
        runtime.set_max_stack_size(limits.engine_stack_bytes());
        // The engine calls this hook at every loop turn and function call,
        // and inside its own long-running built-ins. Answering `true` makes
        // it unwind with an error no script can catch.
        let watch = Rc::new(Watch::default());
        let hook_watch = Rc::clone(&watch);
        runtime.set_interrupt_handler(Some(Box::new(move || hook_watch.out_of_time())));
        Ok(Self {
            engine: Engine {
                context,
                runtime,
                watch,
            },
            limits,
        })
    }

    /// The limits this sandbox was created with.
    #[must_use]
    pub fn limits(&self) -> Limits {
        self.limits
    }

    /// Runs `source` as a script and returns its last value, the way a
    /// console shows the value of what was typed.
    ///
    /// Globals the script defines stay for later calls. The script runs as
    /// ordinary (sloppy) code unless it says `"use strict"` itself.
    ///
    /// # Errors
    ///
    /// Any [`JsError`]. A script whose last value cannot be copied out (a
    /// function, say) fails with [`JsError::Conversion`] even though it ran.
    pub fn eval(&mut self, source: &str) -> Result<Value, JsError> {
        let size_limit = self.limits.memory_bytes;
        self.enter(Step::Load, |ctx, watch| {
            let last = evaluate(ctx, source)?;
            convert::from_js(&last, &mut Budget::new(size_limit, watch))
        })
    }

    /// Runs `body` inside the engine and turns what went wrong, if anything,
    /// into a [`JsError`].
    fn enter<T>(
        &mut self,
        step: Step,
        body: impl FnOnce(&Ctx<'_>, &Watch) -> Result<T, Failure>,
    ) -> Result<T, JsError> {
        // The runtime is only held so that it outlives the context.
        let _ = &self.engine.runtime;
        let watch = &self.engine.watch;
        watch.start(self.limits.time_per_call);
        let outcome = self.engine.context.with(|ctx| {
            let outcome = body(&ctx, watch).map_err(|failure| explain(&ctx, failure, step));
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
        Failure::TooLarge => JsError::MemoryLimit,
        Failure::OutOfTime => JsError::TimeLimit,
        Failure::Engine(rquickjs::Error::Exception) => explain_thrown(ctx, step),
        Failure::Engine(rquickjs::Error::Allocation) => JsError::MemoryLimit,
        Failure::Engine(other) => {
            convert::clear_pending_exception(ctx);
            JsError::Conversion(other.to_string())
        }
    }
}

/// Describes the value a script threw.
fn explain_thrown(ctx: &Ctx<'_>, step: Step) -> JsError {
    let thrown = ctx.catch();
    let error = match thrown.as_object() {
        Some(object) if thrown.is_error() => {
            let name = convert::string_property(object, "name").unwrap_or_default();
            let message = convert::string_property(object, "message").unwrap_or_default();
            let stack = convert::string_property(object, "stack").unwrap_or_default();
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
            message: describe_thrown_value(&thrown),
            stack: String::new(),
        },
    };
    // Reading the properties may itself have thrown.
    convert::clear_pending_exception(ctx);
    error
}

/// A short text for a thrown value that is not an `Error` object.
fn describe_thrown_value(thrown: &rquickjs::Value<'_>) -> String {
    match thrown.type_of() {
        Type::String => thrown
            .as_string()
            .and_then(|text| text.to_string().ok())
            .unwrap_or_else(|| "a string that is not valid Unicode".to_owned()),
        Type::Int | Type::Float => thrown
            .as_number()
            .map(|n| n.to_string())
            .unwrap_or_default(),
        Type::Bool => thrown.as_bool().map(|b| b.to_string()).unwrap_or_default(),
        Type::Undefined | Type::Uninitialized => "undefined".to_owned(),
        Type::Null => "null".to_owned(),
        _ => thrown
            .as_object()
            .and_then(|object| convert::string_property(object, "message"))
            .unwrap_or_else(|| format!("a value of type {} was thrown", thrown.type_name())),
    }
}
