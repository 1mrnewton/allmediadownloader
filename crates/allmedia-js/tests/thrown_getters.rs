//! The name, message and stack of a thrown value are read through whatever
//! getters the script defined for them. Those getters are the script's code
//! like any other: the limits hold while they run, and a limit hit there
//! poisons the sandbox.

use std::time::{Duration, Instant};

use allmedia_js::{JsError, Limits, Sandbox, Value};

const TIME: Duration = Duration::from_millis(300);

fn sandbox(time_per_call: Duration) -> Sandbox {
    Sandbox::new(Limits {
        memory_bytes: 8 * 1024 * 1024,
        time_per_call,
        ..Limits::default()
    })
    .expect("a sandbox")
}

/// Runs `source` with plenty of time and expects it to end at `limit`, with
/// the sandbox poisoned afterwards.
fn assert_ends_at(limit: &JsError, source: &str) {
    let mut js = sandbox(Duration::from_secs(20));
    assert_eq!(js.eval(source).as_ref(), Err(limit), "{source}");
    assert!(js.is_poisoned(), "{source}");
    assert_eq!(js.eval("1 + 1"), Err(JsError::Poisoned), "{source}");
}

#[test]
fn a_getter_that_fills_the_memory_ends_the_call_at_the_memory_limit() {
    assert_ends_at(
        &JsError::MemoryLimit,
        "var error = new Error('x');
         Object.defineProperty(error, 'message', {
             get: function () { var all = []; for (;;) { all.push('item ' + all.length); } }
         });
         throw error;",
    );
}

#[test]
fn a_getter_that_asks_for_too_much_at_once_ends_the_call_at_the_memory_limit() {
    for key in ["name", "message", "stack"] {
        assert_ends_at(
            &JsError::MemoryLimit,
            &format!(
                "var error = new Error('x');
                 Object.defineProperty(error, '{key}', {{
                     get: function () {{ return new Uint8Array(1e9); }}
                 }});
                 throw error;"
            ),
        );
    }
}

#[test]
fn a_getter_on_a_thrown_object_that_is_not_an_error_is_bound_the_same() {
    assert_ends_at(
        &JsError::MemoryLimit,
        "throw { get message() { var all = []; for (;;) { all.push('item ' + all.length); } } };",
    );
    assert_ends_at(
        &JsError::MemoryLimit,
        "throw new Proxy({}, { get: function () { return new Uint8Array(1e9); } });",
    );
}

#[test]
fn a_getter_that_never_returns_ends_the_call_at_the_time_limit() {
    let mut js = sandbox(TIME);
    let started = Instant::now();
    let error = js
        .eval(
            "var error = new Error('x');
             Object.defineProperty(error, 'message', { get: function () { for (;;) {} } });
             throw error;",
        )
        .expect_err("never returns");
    let took = started.elapsed();
    assert_eq!(error, JsError::TimeLimit);
    assert!(took < TIME * 2, "took {took:?}");
    assert!(js.is_poisoned());
}

#[test]
fn a_getter_that_throws_an_error_with_the_same_getter_is_not_followed() {
    // Each read of the message throws a new error whose message is read by
    // the same getter. Nobody follows that chain: the first failed read
    // decides. The error is one no script can catch, so the engine counts as
    // having given up.
    assert_ends_at(
        &JsError::MemoryLimit,
        "function again() {
             var error = new InternalError('x');
             Object.defineProperty(error, 'message', { get: again });
             throw error;
         }
         again();",
    );
}

#[test]
fn a_getter_that_throws_something_of_its_own_only_loses_its_text() {
    let mut js = sandbox(TIME);
    let error = js
        .eval(
            "var error = new TypeError('x');
             Object.defineProperty(error, 'message', { get: function () { throw 'no'; } });
             throw error;",
        )
        .expect_err("throws");
    assert!(
        matches!(&error, JsError::Exception { name, message, .. }
            if name == "TypeError" && message.is_empty()),
        "{error:?}"
    );
    assert!(!js.is_poisoned());
    assert_eq!(js.eval("1 + 1"), Ok(Value::from(2)));
}

#[test]
fn a_getter_for_the_message_runs_and_its_text_is_what_arrives() {
    let mut js = sandbox(TIME);
    let error = js
        .eval(
            "var asked = 0;
             var error = new Error('the plain message');
             Object.defineProperty(error, 'message', {
                 get: function () { asked++; return 'from the getter'; }
             });
             throw error;",
        )
        .expect_err("throws");
    assert!(
        matches!(&error, JsError::Exception { message, .. } if message == "from the getter"),
        "{error:?}"
    );
    assert_eq!(js.eval("asked"), Ok(Value::from(1)));
}
