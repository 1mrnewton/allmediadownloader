//! The limit of the memory bound, kept as a script: a script written to
//! exhaust memory can end the whole process.
//!
//! This file holds one test and it is ignored on purpose. Read its comment
//! before running it.

use allmedia_js::{JsError, Limits, Sandbox, Value};

/// One line, the default limits, the public API and nothing else.
///
/// `bound` calls `z.bind` with four thousand arguments. For a bound function
/// the engine first creates the function object (small) and then asks for
/// the block that holds the arguments (64 KiB). The loop keeps every bound
/// function, so memory fills up in steps of 64 KiB, and the request that
/// finally fails is almost always the one for the large block. The engine
/// then frees the half-made function object, and the code that frees it
/// reads the block that was never there.
const SCRIPT: &str = "function z(){}\
    var bound=new Function('z','return z.bind(z,'+'0,'.repeat(4000)+'0)');\
    for(var keep=null;;)keep=[bound(z),keep]";

/// Ends the test process with a segmentation fault (signal 11). It does not
/// fail, it takes every other test in the same run down with it, and on
/// macOS it leaves a crash report in the user's `Library/Logs`. That is why
/// it is ignored and alone in its file.
///
/// It is kept as the record of what the crate does not promise (see "Where
/// the guarantees end" in the README): the memory bound holds for a script
/// that is not written to break it. This one is. The engine runs out of
/// memory halfway through `Function.prototype.bind` and then reads a null
/// pointer while cleaning up (`js_bound_function_finalizer`, QuickJS as
/// bundled with rquickjs 0.15.0). Measured on aarch64 macOS in a debug
/// build: the process died under every one of twelve memory limits from
/// 1 MiB to 64 MiB, the default among them.
///
/// Other built-ins have the same kind of gap, and closing them one at a time
/// was given up for a stated limit. What the test is for: after an update of
/// the engine, run it by itself.
///
/// ```text
/// ALLMEDIA_KNOWN_ABORT=1 cargo test -p allmedia-js --test known_abort -- --ignored
/// ```
///
/// Without the variable it does nothing, so that running every ignored test
/// of the workspace (those that need the internet) does not end here.
///
/// If the process still dies, nothing has changed. If the test passes, this
/// script has been dealt with upstream: find out whether the whole kind has,
/// before any promise in the README is made stronger.
#[test]
#[ignore = "ends the test process with a segmentation fault; kept as the record of a stated limit"]
fn a_script_written_to_exhaust_memory_ends_the_process() {
    if std::env::var_os("ALLMEDIA_KNOWN_ABORT").is_none() {
        eprintln!("skipped: set ALLMEDIA_KNOWN_ABORT=1 to run it, by itself");
        return;
    }
    let mut js = Sandbox::new(Limits::default()).expect("a sandbox");
    let outcome = js.eval(SCRIPT);
    // Not reached with the engine as it is today.
    assert_eq!(outcome, Err(JsError::MemoryLimit));
    assert!(js.is_poisoned());
    let mut fresh = Sandbox::new(Limits::default()).expect("a sandbox");
    assert_eq!(fresh.eval("6 * 7"), Ok(Value::from(42)));
}
