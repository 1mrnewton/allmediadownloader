//! The sandbox the rest of the program sees: an engine on a thread of its own.

use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread;
use std::time::Duration;

use crate::engine::{Engine, LONGEST_CALL};
use crate::{JsError, Limits, Value};

/// Stack the sandbox's thread gets on top of [`Limits::stack_bytes`]: room
/// for the engine's own functions below the point where it stops a script.
const STACK_HEADROOM: usize = 512 * 1024;

/// One thing the sandbox's thread is asked to do.
enum Request {
    Eval(String),
    Run(String),
    Call { name: String, arguments: Vec<Value> },
}

type Reply = Result<Value, JsError>;

/// The two ends of the conversation with the sandbox's thread. Dropping
/// them is how the thread is told to finish.
struct Worker {
    requests: Sender<Request>,
    replies: Receiver<Reply>,
    stage: Arc<Stage>,
}

/// Threads whose caller stopped waiting while they were still inside a
/// script, and that have not finished yet.
static RUNAWAY_THREADS: AtomicUsize = AtomicUsize::new(0);

/// Where a sandbox's thread is in its life, shared between the thread and
/// the sandbox so that runaway threads are counted exactly.
struct Stage(AtomicU8);

impl Stage {
    const RUNNING: u8 = 0;
    const GIVEN_UP_ON: u8 = 1;
    const FINISHED: u8 = 2;

    fn new() -> Self {
        Self(AtomicU8::new(Self::RUNNING))
    }

    /// The caller stops waiting for a thread that may still be running.
    fn give_up(&self) {
        // Counted first, so the thread can never take its one away before
        // it is there.
        RUNAWAY_THREADS.fetch_add(1, Ordering::SeqCst);
        let was_running = self
            .0
            .compare_exchange(
                Self::RUNNING,
                Self::GIVEN_UP_ON,
                Ordering::SeqCst,
                Ordering::SeqCst,
            )
            .is_ok();
        if !was_running {
            RUNAWAY_THREADS.fetch_sub(1, Ordering::SeqCst);
        }
    }
}

/// Marks the thread finished when the thread ends, however it ends.
struct FinishOnDrop(Arc<Stage>);

impl Drop for FinishOnDrop {
    fn drop(&mut self) {
        if self.0.0.swap(Stage::FINISHED, Ordering::SeqCst) == Stage::GIVEN_UP_ON {
            RUNAWAY_THREADS.fetch_sub(1, Ordering::SeqCst);
        }
    }
}

/// An isolated JavaScript engine for running a site's own scripts.
///
/// Each sandbox has its own engine, its own globals and its own thread;
/// two sandboxes share nothing. A script gets the JavaScript language and
/// nothing else: there is no way from inside to open a file, reach the
/// network, start a process, read the environment or load a module.
///
/// # In the caller's process
///
/// The engine is C code running in the same process as the caller. Two
/// things follow, and neither is promised away: a script written to exhaust
/// memory can end the whole process ([`Limits::memory_bytes`] has the
/// example), and a few built-in operations cannot be interrupted, so the
/// sandbox's thread may run on after its caller was released
/// ([`runaway_threads`](Self::runaway_threads)). Run scripts whose source
/// you have a reason to rely on.
///
/// # Calls block
///
/// [`eval`](Self::eval), [`run`](Self::run) and [`call`](Self::call) wait
/// for the script, for as long as [`Limits::time_per_call`]. From async code,
/// call them on a blocking thread (`spawn_blocking` or the like), not on the
/// executor. The sandbox can be sent to another thread between calls.
///
/// # After a limit
///
/// Once a call returns [`JsError::TimeLimit`] or [`JsError::MemoryLimit`]
/// the sandbox is poisoned: the script was cut off somewhere in the middle
/// and its state means nothing any more, so the engine is thrown away and
/// every later call returns [`JsError::Poisoned`]. Create a new sandbox; it
/// is cheap. Any other error, including a script's own exception and a stack
/// overflow, leaves the sandbox usable.
pub struct Sandbox {
    /// `None` once the sandbox is poisoned.
    worker: Option<Worker>,
    limits: Limits,
}

impl fmt::Debug for Sandbox {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Sandbox")
            .field("limits", &self.limits)
            .field("poisoned", &self.is_poisoned())
            .finish()
    }
}

impl Sandbox {
    /// Creates a sandbox with its own engine, its own globals and its own
    /// thread.
    ///
    /// # Errors
    ///
    /// [`JsError::MemoryLimit`] when the engine or its thread cannot be
    /// created, which only happens when the whole process is out of memory
    /// or threads.
    pub fn new(limits: Limits) -> Result<Self, JsError> {
        let (requests, inbox) = mpsc::channel();
        let (outbox, replies) = mpsc::channel();
        let stage = Arc::new(Stage::new());
        let finish = FinishOnDrop(Arc::clone(&stage));
        thread::Builder::new()
            .name("allmedia-js".to_owned())
            .stack_size(limits.engine_stack_bytes() + STACK_HEADROOM)
            .spawn(move || {
                // Declared first, so dropped last: after the engine is gone.
                let _finish = finish;
                serve(limits, &inbox, &outbox);
            })
            .map_err(|_| JsError::MemoryLimit)?;
        // The thread's first word says whether the engine came up.
        match replies.recv() {
            Ok(Ok(_)) => Ok(Self {
                worker: Some(Worker {
                    requests,
                    replies,
                    stage,
                }),
                limits,
            }),
            Ok(Err(error)) => Err(error),
            Err(_) => Err(JsError::MemoryLimit),
        }
    }

    /// The limits this sandbox was created with.
    #[must_use]
    pub fn limits(&self) -> Limits {
        self.limits
    }

    /// True once a call has hit the time or memory limit. A poisoned sandbox
    /// answers every call with [`JsError::Poisoned`].
    #[must_use]
    pub fn is_poisoned(&self) -> bool {
        self.worker.is_none()
    }

    /// How many sandbox threads in this process are still busy with a script
    /// their caller has already been told ran out of time.
    ///
    /// Normally zero. The engine stops a script by looking at the clock at
    /// every loop turn and function call, but a single long built-in
    /// operation (see [`Limits::time_per_call`]) gives it no chance to look.
    /// The caller gets [`JsError::TimeLimit`] on time all the same; the
    /// thread, which nothing can stop from outside, goes on until that
    /// operation ends, then frees its engine and finishes. Until then it
    /// keeps a processor core busy and up to [`Limits::memory_bytes`] of
    /// memory. A program that runs many scripts can read this number and
    /// hold back new sandboxes while it is not zero.
    #[must_use]
    pub fn runaway_threads() -> usize {
        RUNAWAY_THREADS.load(Ordering::SeqCst)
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
    /// function, say) fails with [`JsError::Conversion`] even though it ran;
    /// use [`run`](Self::run) when the value does not matter.
    pub fn eval(&mut self, source: &str) -> Result<Value, JsError> {
        self.ask(Request::Eval(source.to_owned()))
    }

    /// Runs `source` as a script and ignores its last value. This is the way
    /// to load a script whose job is to define functions: it cannot fail
    /// because of what the last statement happens to evaluate to.
    ///
    /// # Errors
    ///
    /// Any [`JsError`] except [`JsError::Conversion`].
    pub fn run(&mut self, source: &str) -> Result<(), JsError> {
        self.ask(Request::Run(source.to_owned())).map(drop)
    }

    /// Calls a function an earlier [`eval`](Self::eval) or
    /// [`run`](Self::run) defined at the top level of a script, and returns
    /// what it returns.
    ///
    /// `function_name` is a plain name such as `decode`: ASCII letters,
    /// digits, `_` and `$`, not starting with a digit. It may have been
    /// declared with `function`, `var`, `let`, `const` or `class`. To reach a
    /// method of an object, define a small function that calls it.
    ///
    /// Inside the function `this` is `undefined` in strict code and the
    /// global object otherwise, as for any plain call.
    ///
    /// # Errors
    ///
    /// [`JsError::NotAFunction`] when the name is not such a name or does
    /// not refer to a function, and otherwise any [`JsError`] except
    /// [`JsError::Syntax`].
    pub fn call(&mut self, function_name: &str, arguments: &[Value]) -> Result<Value, JsError> {
        self.ask(Request::Call {
            name: function_name.to_owned(),
            arguments: arguments.to_vec(),
        })
    }

    /// Hands a request to the sandbox's thread and waits for the answer,
    /// but not for ever.
    fn ask(&mut self, request: Request) -> Reply {
        let Some(worker) = &self.worker else {
            return Err(JsError::Poisoned);
        };
        let reply = if worker.requests.send(request).is_ok() {
            worker
                .replies
                .recv_timeout(patience(self.limits.time_per_call))
        } else {
            Err(RecvTimeoutError::Disconnected)
        };
        let reply = match reply {
            Ok(reply) => reply,
            // The engine did not stop the script in time. That happens when
            // the script sits inside a single built-in operation that never
            // looks at the clock. Nothing can stop a thread from outside, so
            // the thread is left to finish on its own and frees the engine
            // then; the caller gets its answer now.
            Err(RecvTimeoutError::Timeout) => {
                worker.stage.give_up();
                Err(JsError::TimeLimit)
            }
            // The thread is gone without an answer: it panicked.
            Err(RecvTimeoutError::Disconnected) => Err(JsError::Poisoned),
        };
        if reply
            .as_ref()
            .is_err_and(|error| error.is_limit() || *error == JsError::Poisoned)
        {
            // Dropping the channel ends tells the thread to finish.
            self.worker = None;
        }
        reply
    }
}

/// How long a caller waits for an answer: the script's own time, plus a
/// margin for the engine to notice, unwind and reply.
fn patience(time_per_call: Duration) -> Duration {
    let time = time_per_call.min(LONGEST_CALL);
    time + (time / 2).clamp(Duration::from_millis(50), Duration::from_secs(1))
}

/// The life of a sandbox's thread: build the engine, say so, then answer
/// requests until the sandbox is dropped or a limit is hit.
fn serve(limits: Limits, requests: &Receiver<Request>, replies: &Sender<Reply>) {
    let engine = match Engine::new(limits) {
        Ok(engine) => engine,
        Err(error) => {
            let _ = replies.send(Err(error));
            return;
        }
    };
    if replies.send(Ok(Value::Undefined)).is_err() {
        return;
    }
    while let Ok(request) = requests.recv() {
        let reply = match request {
            Request::Eval(source) => engine.eval(&source),
            Request::Run(source) => engine.run(&source).map(|()| Value::Undefined),
            Request::Call { name, arguments } => engine.call(&name, &arguments),
        };
        let hit_a_limit = reply.as_ref().is_err_and(JsError::is_limit);
        if replies.send(reply).is_err() || hit_a_limit {
            break;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;

    /// Where a sandbox's thread is in its life, to be looked at after the
    /// sandbox is gone.
    fn stage_of(sandbox: &Sandbox) -> Arc<Stage> {
        let worker = sandbox.worker.as_ref().expect("not poisoned");
        Arc::clone(&worker.stage)
    }

    /// Waits until a sandbox's thread has freed its engine and ended.
    /// Dropping a sandbox only tells the thread to finish, so a test about
    /// what freeing the engine does has to wait for it.
    fn wait_for_the_end(stage: &Stage) {
        let started = Instant::now();
        while stage.0.load(Ordering::SeqCst) != Stage::FINISHED {
            assert!(
                started.elapsed() < Duration::from_secs(10),
                "the sandbox's thread did not end"
            );
            thread::sleep(Duration::from_millis(1));
        }
    }

    /// Drops a sandbox and waits until its engine is freed.
    fn tear_down(sandbox: Sandbox) {
        let stage = stage_of(&sandbox);
        drop(sandbox);
        wait_for_the_end(&stage);
    }

    #[test]
    fn nothing_stored_in_the_stack_trace_limit_stops_the_engine_from_being_freed() {
        // The engine's own `Error.stackTraceLimit` keeps whatever it is given
        // and does not let go of the value it held before. An object left
        // behind that way is still alive when the engine is freed, and the
        // engine aborts the whole process over it. The sandbox takes that
        // accessor away, so these are ordinary assignments.
        for source in [
            "Error.stackTraceLimit = {}; Error.stackTraceLimit = 1; 1",
            "Error.stackTraceLimit = function () {}; Error.stackTraceLimit = 1; 1",
            "Error.stackTraceLimit = [Error, globalThis]; Error.stackTraceLimit = 'ten'; 1",
            "for (var i = 0; i < 100; i++) {
                 Error.stackTraceLimit = { turn: i };
                 Error.stackTraceLimit = function () { return i; };
                 Error.stackTraceLimit = 'turn ' + i;
             }
             1",
        ] {
            let mut js = Sandbox::new(Limits::default()).expect("a sandbox");
            assert_eq!(js.eval(source), Ok(Value::Number(1.0)), "{source}");
            // The engine is freed on the sandbox's thread, after the drop.
            tear_down(js);
        }
        // Still here: the process outlived every one of those engines.
        let mut fresh = Sandbox::new(Limits::default()).expect("a sandbox");
        assert_eq!(fresh.eval("6 * 7"), Ok(Value::Number(42.0)));
    }

    #[test]
    fn a_stack_trace_limit_stored_in_one_call_and_replaced_in_the_next_is_let_go_of() {
        let mut js = Sandbox::new(Limits::default()).expect("a sandbox");
        js.run("Error.stackTraceLimit = { kept: 'for now' };")
            .expect("run");
        js.run("Error.stackTraceLimit = function () {};")
            .expect("run");
        js.run("Error.stackTraceLimit = 1;").expect("run");
        assert_eq!(
            js.eval("new Error('still fine').message"),
            Ok(Value::from("still fine"))
        );
        tear_down(js);
        let mut fresh = Sandbox::new(Limits::default()).expect("a sandbox");
        assert_eq!(fresh.eval("6 * 7"), Ok(Value::Number(42.0)));
    }

    #[test]
    fn an_engine_thrown_away_at_a_limit_is_freed_whatever_the_stack_trace_limit_held() {
        let mut js = Sandbox::new(Limits {
            memory_bytes: 4 * 1024 * 1024,
            ..Limits::default()
        })
        .expect("a sandbox");
        let stage = stage_of(&js);
        // Here the sandbox frees the engine by itself, when the limit is hit.
        let error = js
            .eval(
                "Error.stackTraceLimit = { held: [] };
                 Error.stackTraceLimit = function () {};
                 Error.stackTraceLimit = 1;
                 var all = [];
                 for (;;) { all.push('item ' + all.length); }",
            )
            .expect_err("the script must run out of memory");
        assert_eq!(error, JsError::MemoryLimit);
        assert!(js.is_poisoned());
        wait_for_the_end(&stage);
        let mut fresh = Sandbox::new(Limits::default()).expect("a sandbox");
        assert_eq!(fresh.eval("6 * 7"), Ok(Value::Number(42.0)));
    }

    #[test]
    fn a_sandbox_can_be_sent_to_another_thread() {
        fn assert_send<T: Send>() {}
        assert_send::<Sandbox>();
    }

    #[test]
    fn patience_is_the_time_limit_plus_a_bounded_margin() {
        let ms = Duration::from_millis;
        assert_eq!(patience(Duration::ZERO), ms(50));
        assert_eq!(patience(ms(10)), ms(60));
        assert_eq!(patience(ms(200)), ms(300));
        assert_eq!(patience(Duration::from_secs(2)), Duration::from_secs(3));
        assert_eq!(patience(Duration::from_secs(60)), Duration::from_secs(61));
        assert_eq!(
            patience(Duration::MAX),
            LONGEST_CALL + Duration::from_secs(1)
        );
    }
}
