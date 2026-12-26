//! A script that keeps allocating in the ordinary ways is stopped by the
//! memory limit, and the process that hosts it carries on.
//!
//! These are the scripts the memory bound is promised for. A script written
//! to run the engine out of memory in a place where the engine does not
//! recover is not among them; that one is in `known_abort.rs`.

use std::time::Duration;

use allmedia_js::{JsError, Limits, Sandbox, Value};

const MEMORY: usize = 8 * 1024 * 1024;

fn sandbox() -> Sandbox {
    Sandbox::new(Limits {
        memory_bytes: MEMORY,
        time_per_call: Duration::from_secs(120),
        ..Limits::default()
    })
    .expect("a sandbox")
}

fn assert_out_of_memory(source: &str) {
    let mut js = sandbox();
    let error = js
        .eval(source)
        .expect_err("the script must run out of memory");
    assert_eq!(error, JsError::MemoryLimit, "{source}");
}

#[test]
fn growing_an_array_without_end_hits_the_limit() {
    assert_out_of_memory("var all = []; for (;;) { all.push('item ' + all.length); }");
}

#[test]
fn growing_an_array_inside_a_function_hits_the_limit() {
    assert_out_of_memory(
        "(function () { var all = []; for (;;) { all.push([all.length, 'x']); } })()",
    );
}

#[test]
fn doubling_a_string_without_end_hits_the_limit() {
    assert_out_of_memory("var text = 'x'; for (;;) { text = [text, text].join(''); }");
}

#[test]
fn a_limit_of_the_engine_itself_is_an_ordinary_exception() {
    let mut js = sandbox();
    // Joined with `+`, the engine only notes that the two halves belong
    // together, so the length reaches the engine's own maximum long before
    // any memory is used. That is the engine's rule, not ours.
    let error = js
        .eval("var text = 'x'; for (;;) { text += text; }")
        .expect_err("too long");
    assert!(
        matches!(&error, JsError::Exception { name, message, .. }
            if name == "InternalError" && message == "string too long"),
        "{error:?}"
    );
    assert_eq!(
        js.eval("text = null; 1 + 1").expect("eval"),
        Value::Number(2.0)
    );
}

#[test]
fn filling_an_object_without_end_hits_the_limit() {
    assert_out_of_memory("var bag = {}; for (var i = 0; ; i++) { bag['key' + i] = i; }");
}

#[test]
fn one_huge_request_hits_the_limit() {
    assert_out_of_memory("new Uint8Array(1e9)");
    assert_out_of_memory("'x'.repeat(1e9)");
    assert_out_of_memory("new Array(1e8).fill(0)");
}

#[test]
fn a_script_that_catches_everything_and_keeps_allocating_still_ends_at_a_limit() {
    let mut js = Sandbox::new(Limits {
        memory_bytes: MEMORY,
        time_per_call: Duration::from_secs(2),
        ..Limits::default()
    })
    .expect("a sandbox");
    // `try`/`catch` does not see the engine's out-of-memory error, which
    // ends this script at the memory limit. With the memory completely full
    // the engine can only throw a bare `null`, and that the loop does catch.
    // Where the memory fills up exactly is the platform's business, so a
    // script like this may also go round catching `null` until its time is
    // up. Either way it never gets more memory, and it does not go on.
    let error = js
        .eval(
            "var all = [];
             for (;;) {
                 try { for (;;) { all.push(new Array(1000).fill(all.length)); } } catch (error) {}
             }",
        )
        .expect_err("the script never ends by itself");
    assert!(error.is_limit(), "{error:?}");
    assert!(js.is_poisoned());
}

#[test]
fn a_script_can_catch_running_out_through_a_promise_and_the_bound_still_holds() {
    let mut js = sandbox();
    // Thrown inside a promise's function, the engine's out-of-memory error
    // becomes a rejection, and the script handles it. This is the documented
    // exception: the call returns normally and the sandbox stays usable.
    let value = js
        .eval(
            "var caught = 'nothing';
             new Promise(function () { new Uint8Array(1e9); })
                 .catch(function (error) { caught = error.message; });
             'went on'",
        )
        .expect("the script caught it");
    assert_eq!(value, Value::from("went on"));
    assert_eq!(js.eval("caught"), Ok(Value::from("out of memory")));
    assert!(!js.is_poisoned());
    // The same script is still held to the same memory.
    assert_eq!(
        js.eval("var all = []; for (;;) { all.push('item ' + all.length); }"),
        Err(JsError::MemoryLimit)
    );
    assert!(js.is_poisoned());
}

#[test]
fn a_script_cannot_give_the_engines_out_of_memory_error_another_message() {
    let mut js = sandbox();
    // The engine would hand every error it builds a stack for to a function
    // stored here, its own out-of-memory error included. The sandbox takes
    // that hook away, so storing a function there does nothing.
    assert_eq!(
        js.eval("typeof Error.prepareStackTrace"),
        Ok(Value::from("undefined"))
    );
    let error = js
        .eval(
            "Error.prepareStackTrace = function (error) {
                 error.message = 'nothing to see';
                 return 'no stack';
             };
             (function () { new Uint8Array(1e9); })()",
        )
        .expect_err("far too much memory");
    assert_eq!(error, JsError::MemoryLimit);
    assert!(js.is_poisoned());
}

#[test]
fn the_host_process_is_still_alive_and_well_afterwards() {
    for _ in 0..5 {
        assert_out_of_memory("var all = []; for (;;) { all.push('item ' + all.length); }");
    }
    // The memory the scripts took is the engine's to give back; the host can
    // still allocate and a new sandbox works.
    let host_side = vec![7u8; 4 * MEMORY];
    assert_eq!(host_side.len(), 4 * MEMORY);
    let mut fresh = sandbox();
    assert_eq!(fresh.eval("6 * 7").expect("eval"), Value::Number(42.0));
}

#[test]
fn a_script_that_stays_under_the_limit_is_not_touched() {
    let mut js = sandbox();
    let value = js
        .eval("var all = []; for (var i = 0; i < 10000; i++) { all.push('item ' + i); } all.length")
        .expect("eval");
    assert_eq!(value, Value::Number(10000.0));
}

#[test]
fn memory_is_given_back_between_calls() {
    let mut js = sandbox();
    // Each call builds about a megabyte and lets go of it; twenty of them
    // only fit under an eight megabyte limit if the memory comes back.
    for _ in 0..20 {
        let value = js
            .eval("(function () { var text = 'x'.repeat(1024 * 1024); return text.length; })()")
            .expect("eval");
        assert_eq!(value, Value::Number(1_048_576.0));
    }
}

#[test]
fn large_strings_stored_in_the_stack_trace_limit_one_over_the_other_are_given_back() {
    let mut js = sandbox();
    // The engine's own `Error.stackTraceLimit` never lets go of the value it
    // is given, so each of these megabytes would stay taken, inside the
    // engine and after it. The sandbox removes that accessor: the name is an
    // ordinary property, and two hundred megabytes pass through a limit of
    // eight.
    let value = js
        .eval(
            "for (var i = 0; i < 200; i++) {
                 Error.stackTraceLimit = 'x'.repeat(1024 * 1024) + i;
             }
             Error.stackTraceLimit.length",
        )
        .expect("each string replaces the one before");
    assert_eq!(value, Value::Number(1_048_579.0));
    assert!(!js.is_poisoned());
}

#[test]
fn a_result_larger_than_the_limit_is_not_copied_out() {
    let mut js = sandbox();
    // Nothing is stored, so the engine is content; the copy would need a
    // slot for each of the four billion holes.
    let error = js
        .eval("var holes = []; holes.length = 4294967295; holes")
        .expect_err("too large");
    assert_eq!(error, JsError::MemoryLimit);
}

#[test]
fn one_string_listed_many_times_is_not_copied_out() {
    let mut js = sandbox();
    // A megabyte held once in the engine, wanted two thousand times over.
    let error = js
        .eval("var text = 'x'.repeat(1024 * 1024); new Array(2000).fill(text)")
        .expect_err("too large");
    assert_eq!(error, JsError::MemoryLimit);
}

#[test]
fn a_string_the_engine_has_no_room_to_write_out_is_the_memory_limit() {
    let mut js = sandbox();
    // Three megabytes of text sit in the engine. To hand them over, the
    // engine writes them out as UTF-8 in its own memory, two bytes for each
    // of these letters: six megabytes more, which the limit of eight does
    // not hold.
    js.run("var text = '\u{e9}'.repeat(3 * 1024 * 1024);")
        .expect("three megabytes fit");
    assert_eq!(js.eval("text"), Err(JsError::MemoryLimit));
    assert!(js.is_poisoned());
}

#[test]
fn plain_ascii_text_needs_no_second_copy_inside_the_engine() {
    let mut js = sandbox();
    // Five megabytes under a limit of eight: there is no room for a second
    // copy in the engine, and none is needed.
    let text = js
        .eval("'x'.repeat(5 * 1024 * 1024)")
        .expect("copied straight out");
    assert_eq!(text.as_str().map(str::len), Some(5 * 1024 * 1024));
}

#[test]
fn zero_memory_runs_nothing() {
    let mut js = Sandbox::new(Limits {
        memory_bytes: 0,
        ..Limits::default()
    })
    .expect("a sandbox");
    assert_eq!(
        js.eval("1 + 1").expect_err("no memory"),
        JsError::MemoryLimit
    );
}
