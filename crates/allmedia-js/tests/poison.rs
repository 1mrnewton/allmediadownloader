//! What a sandbox does after a limit was hit: it is poisoned and says so.

use std::time::{Duration, Instant};

use allmedia_js::{JsError, Limits, Sandbox, Value};

/// For scripts that must not run out of time, however busy the machine is.
fn sandbox() -> Sandbox {
    sandbox_with(Duration::from_secs(120))
}

/// For scripts that never end. Two seconds are plenty for the few words some
/// of them run before that.
fn impatient() -> Sandbox {
    sandbox_with(Duration::from_secs(2))
}

fn sandbox_with(time_per_call: Duration) -> Sandbox {
    Sandbox::new(Limits {
        memory_bytes: 8 * 1024 * 1024,
        time_per_call,
        ..Limits::default()
    })
    .expect("a sandbox")
}

fn assert_poisoned(js: &mut Sandbox) {
    assert!(js.is_poisoned());
    assert_eq!(js.eval("1 + 1").expect_err("poisoned"), JsError::Poisoned);
    assert_eq!(
        js.run("var x = 1;").expect_err("poisoned"),
        JsError::Poisoned
    );
    assert_eq!(
        js.call("parseInt", &[Value::from("1")])
            .expect_err("poisoned"),
        JsError::Poisoned
    );
}

#[test]
fn a_new_sandbox_is_not_poisoned() {
    let mut js = sandbox();
    assert!(!js.is_poisoned());
    assert_eq!(js.eval("1 + 1").expect("eval"), Value::Number(2.0));
    assert!(!js.is_poisoned());
}

#[test]
fn the_time_limit_poisons_the_sandbox() {
    let mut js = impatient();
    js.run("var before = 'set';").expect("run");
    assert_eq!(
        js.eval("for (;;) {}").expect_err("stop"),
        JsError::TimeLimit
    );
    assert_poisoned(&mut js);
}

#[test]
fn the_memory_limit_poisons_the_sandbox() {
    let mut js = sandbox();
    let error = js.eval("var all = []; for (;;) { all.push('item ' + all.length); }");
    assert_eq!(error.expect_err("stop"), JsError::MemoryLimit);
    assert_poisoned(&mut js);
}

#[test]
fn a_limit_hit_inside_a_call_poisons_the_sandbox_too() {
    let mut js = impatient();
    js.run("function spin() { for (;;) {} }").expect("run");
    assert_eq!(js.call("spin", &[]).expect_err("stop"), JsError::TimeLimit);
    assert_poisoned(&mut js);
}

#[test]
fn a_result_too_large_to_copy_poisons_the_sandbox() {
    let mut js = sandbox();
    let error = js
        .eval("var holes = []; holes.length = 4294967295; holes")
        .expect_err("too large");
    assert_eq!(error, JsError::MemoryLimit);
    assert_poisoned(&mut js);
}

#[test]
fn a_poisoned_sandbox_answers_at_once() {
    let mut js = impatient();
    js.eval("for (;;) {}").expect_err("stop");
    // Not after the limit, that is. A hundred of those are 200 seconds.
    let started = Instant::now();
    for _ in 0..100 {
        assert_eq!(
            js.eval("for (;;) {}").expect_err("poisoned"),
            JsError::Poisoned
        );
    }
    assert!(
        started.elapsed() < Duration::from_secs(20),
        "{:?}",
        started.elapsed()
    );
}

#[test]
fn errors_that_are_not_limits_leave_the_sandbox_usable() {
    let mut js = sandbox();
    js.run("var kept = 41; function down() { down(); }")
        .expect("run");

    assert!(matches!(
        js.eval("syntax error here"),
        Err(JsError::Syntax { .. })
    ));
    assert!(matches!(
        js.eval("throw new Error('x')"),
        Err(JsError::Exception { .. })
    ));
    assert!(matches!(js.eval("down()"), Err(JsError::Exception { .. })));
    assert!(matches!(
        js.eval("(function () {})"),
        Err(JsError::Conversion(_))
    ));
    assert!(matches!(
        js.call("missing", &[]),
        Err(JsError::NotAFunction(_))
    ));

    assert!(!js.is_poisoned());
    assert_eq!(js.eval("kept + 1").expect("eval"), Value::Number(42.0));
}

#[test]
fn a_fresh_sandbox_replaces_a_poisoned_one() {
    let mut js = impatient();
    js.eval("for (;;) {}").expect_err("stop");
    assert!(js.is_poisoned());
    js = sandbox();
    assert_eq!(js.eval("'back'").expect("eval"), Value::from("back"));
}
