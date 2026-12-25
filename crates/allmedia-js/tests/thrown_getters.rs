//! The name, message and stack of a thrown value are read through whatever
//! getters the script defined for them. Those getters are the script's code
//! like any other: the limits hold while they run, and a limit hit there
//! poisons the sandbox.

use std::time::Duration;

use allmedia_js::{JsError, Limits, Sandbox};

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
