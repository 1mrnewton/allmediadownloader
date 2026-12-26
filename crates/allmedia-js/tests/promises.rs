//! Promise callbacks run when the script that queued them is done.

use std::time::Duration;

use allmedia_js::{JsError, Limits, Sandbox, Value};

fn sandbox() -> Sandbox {
    Sandbox::new(Limits::default()).expect("a sandbox")
}

/// A sandbox with little memory and plenty of time, for scripts that are
/// meant to run out of the first.
fn small_sandbox() -> Sandbox {
    Sandbox::new(Limits {
        memory_bytes: 8 * 1024 * 1024,
        time_per_call: Duration::from_secs(120),
        ..Limits::default()
    })
    .expect("a sandbox")
}

/// Runs `source` in a small sandbox and expects the memory limit, with the
/// sandbox poisoned afterwards.
fn assert_out_of_memory(source: &str) {
    let mut js = small_sandbox();
    assert_eq!(js.eval(source), Err(JsError::MemoryLimit), "{source}");
    assert!(js.is_poisoned(), "{source}");
    assert_eq!(js.eval("1 + 1"), Err(JsError::Poisoned), "{source}");
}

#[test]
fn callbacks_run_before_the_call_returns() {
    let mut js = sandbox();
    js.run("var seen = []; Promise.resolve(1).then(function (v) { seen.push(v); });")
        .expect("run");
    assert_eq!(
        js.eval("seen").expect("eval"),
        Value::Array(vec![Value::from(1)])
    );
}

#[test]
fn the_value_of_a_script_is_taken_before_its_callbacks_run() {
    let mut js = sandbox();
    let value = js
        .eval("var count = 0; queueMicrotask(function () { count = 1; }); count")
        .expect("eval");
    assert_eq!(value, Value::Number(0.0));
    assert_eq!(js.eval("count").expect("eval"), Value::Number(1.0));
}

#[test]
fn a_chain_of_callbacks_runs_to_its_end() {
    let mut js = sandbox();
    js.run(
        "var total = 0;
         var chain = Promise.resolve(0);
         for (var i = 1; i <= 100; i++) {
             chain = chain.then(function (sum) { total = sum + 1; return total; });
         }",
    )
    .expect("run");
    assert_eq!(js.eval("total").expect("eval"), Value::Number(100.0));
}

#[test]
fn async_functions_finish() {
    let mut js = sandbox();
    js.run(
        "var answer;
         async function twice(n) { return (await n) * 2; }
         twice(21).then(function (v) { answer = v; });",
    )
    .expect("run");
    assert_eq!(js.eval("answer").expect("eval"), Value::Number(42.0));
}

#[test]
fn a_callback_that_throws_is_nobodys_error_and_the_rest_still_run() {
    let mut js = sandbox();
    let value = js
        .eval(
            "var after = false;
             queueMicrotask(function () { throw new Error('lost'); });
             queueMicrotask(function () { after = true; });
             'done'",
        )
        .expect("eval");
    assert_eq!(value, Value::from("done"));
    assert_eq!(js.eval("after").expect("eval"), Value::Bool(true));
}

#[test]
fn a_rejection_nobody_handles_is_not_an_error() {
    let mut js = sandbox();
    assert_eq!(
        js.eval("Promise.reject(new Error('unseen')); 1")
            .expect("eval"),
        Value::from(1)
    );
}

#[test]
fn callbacks_run_even_when_the_script_ended_by_throwing() {
    let mut js = sandbox();
    let error = js
        .eval("var ran = false; queueMicrotask(function () { ran = true; }); throw new Error('x')")
        .expect_err("throws");
    assert!(matches!(error, JsError::Exception { .. }), "{error:?}");
    assert_eq!(js.eval("ran").expect("eval"), Value::Bool(true));
}

#[test]
fn a_promise_itself_cannot_be_returned() {
    let mut js = sandbox();
    let error = js.eval("Promise.resolve(1)").expect_err("a promise");
    assert!(matches!(error, JsError::Conversion(_)), "{error:?}");
}

#[test]
fn an_async_function_that_fills_the_memory_ends_the_call_at_the_memory_limit() {
    // Inside an async function running out of memory does not end the
    // script: it rejects the promise the function returned. Nobody handles
    // that promise, and the failure must not vanish with it.
    assert_out_of_memory(
        "(async function () {
             var all = [];
             for (;;) { all.push('item ' + all.length); }
         })();
         'returned'",
    );
}

#[test]
fn a_promise_whose_function_asks_for_too_much_ends_the_call_at_the_memory_limit() {
    assert_out_of_memory("new Promise(function () { new Uint8Array(1e9); }); 'returned'");
}

#[test]
fn a_chain_of_callbacks_that_fills_the_memory_ends_the_call_at_the_memory_limit() {
    // Each callback keeps a little and queues the next. When the memory is
    // gone the engine cannot even queue a callback, and the chain just
    // stops; the call must still say why.
    assert_out_of_memory(
        "var all = [];
         (function next() {
             all.push({ index: all.length });
             Promise.resolve().then(next);
         })();
         'returned'",
    );
}

#[test]
fn a_callback_that_awaits_and_fills_the_memory_ends_the_call_at_the_memory_limit() {
    assert_out_of_memory(
        "var all = [];
         (async function () {
             for (;;) { all.push(await ('item ' + all.length)); }
         })();
         'returned'",
    );
}

#[test]
fn a_promise_rejected_with_null_and_left_alone_looks_like_the_memory_limit() {
    // A bare `null` is what the engine throws when it has no memory left to
    // build an error, so a script that rejects with one and handles it
    // nowhere is taken for that, as an uncaught `throw null` is.
    assert_out_of_memory("Promise.reject(null); 'returned'");
    // Handled, even later in the same call, it is the script's own business.
    let mut js = small_sandbox();
    let value = js.eval(
        "var seen = 'nothing';
         var rejected = Promise.reject(null);
         rejected.catch(function (reason) { seen = String(reason); });
         'returned'",
    );
    assert_eq!(value, Ok(Value::from("returned")));
    assert_eq!(js.eval("seen"), Ok(Value::from("null")));
}
