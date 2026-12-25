//! Runaway recursion is stopped by the stack limit.

use allmedia_js::{JsError, Limits, Sandbox, Value};

fn sandbox() -> Sandbox {
    Sandbox::new(Limits::default()).expect("a sandbox")
}

fn assert_stack_overflow(error: &JsError) {
    match error {
        JsError::Exception { name, message, .. } => {
            assert_eq!(name, "RangeError", "{error:?}");
            assert!(message.contains("stack"), "{error:?}");
        }
        other => panic!("expected a RangeError, got {other:?}"),
    }
}

#[test]
fn endless_recursion_ends_in_a_range_error() {
    let mut js = sandbox();
    let error = js
        .eval("function down(n) { return down(n + 1) + 1; } down(0)")
        .expect_err("stop");
    assert_stack_overflow(&error);
}

#[test]
fn two_functions_calling_each_other_are_stopped_too() {
    let mut js = sandbox();
    let error = js
        .eval("function ping(n) { return pong(n); } function pong(n) { return ping(n); } ping(0)")
        .expect_err("stop");
    assert_stack_overflow(&error);
}

#[test]
fn the_sandbox_still_works_after_a_stack_overflow() {
    let mut js = sandbox();
    js.eval("function down(n) { return down(n + 1); } down(0)")
        .expect_err("stop");
    assert_eq!(js.eval("1 + 1").expect("eval"), Value::Number(2.0));
}

#[test]
fn a_script_can_catch_its_own_overflow_and_go_on() {
    let mut js = sandbox();
    let value = js
        .eval(
            "var depth = 0;
             function down() { depth++; down(); }
             try { down(); } catch (error) { depth = -depth; }
             depth < 0",
        )
        .expect("eval");
    assert_eq!(value, Value::Bool(true));
}

#[test]
fn recursion_that_ends_is_left_alone() {
    let mut js = sandbox();
    // Eighty deep fits the default stack in a debug build too, where one
    // nested call takes about nine times the stack it does when optimised.
    let value = js
        .eval("function sum(n) { return n === 0 ? 0 : n + sum(n - 1); } sum(80)")
        .expect("eval");
    assert_eq!(value, Value::Number(3240.0));
}

#[test]
fn the_limit_does_not_depend_on_the_callers_thread() {
    // The sandbox runs on its own thread, so a caller with a very small
    // stack gets the same depth as one with a large stack, and its own stack
    // is never at risk.
    let depth_on_a_thread_with = |stack_size: usize| {
        std::thread::Builder::new()
            .stack_size(stack_size)
            .spawn(|| {
                let mut js = sandbox();
                js.eval(
                    "var depth = 0;
                     function down() { depth++; down(); }
                     try { down(); } catch (error) {}
                     depth",
                )
                .expect("eval")
                .as_f64()
                .expect("a number")
            })
            .expect("spawn")
            .join()
            .expect("join")
    };
    let small = depth_on_a_thread_with(128 * 1024);
    let large = depth_on_a_thread_with(8 * 1024 * 1024);
    assert_eq!(small, large);
    assert!(small >= 80.0, "{small}");
}

#[test]
fn a_smaller_stack_stops_recursion_sooner() {
    let count = |stack_bytes| {
        let mut js = Sandbox::new(Limits {
            stack_bytes,
            ..Limits::default()
        })
        .expect("a sandbox");
        js.eval(
            "var depth = 0;
             function down() { depth++; down(); }
             try { down(); } catch (error) {}
             depth",
        )
        .expect("eval")
        .as_f64()
        .expect("a number")
    };
    let small = count(128 * 1024);
    let large = count(512 * 1024);
    assert!(small >= 4.0, "{small}");
    assert!(large > small * 3.0, "small {small}, large {large}");
}

#[test]
fn source_nested_absurdly_deep_is_refused_not_crashed_on() {
    let mut js = sandbox();
    let source = format!("{}1{}", "(".repeat(200_000), ")".repeat(200_000));
    let error = js.eval(&source).expect_err("too deep");
    assert!(
        matches!(error, JsError::Exception { .. } | JsError::Syntax { .. }),
        "{error:?}"
    );
    assert_eq!(js.eval("2 + 2").expect("eval"), Value::Number(4.0));
}

#[test]
fn data_nested_absurdly_deep_does_not_overflow_the_engine() {
    let mut js = sandbox();
    // Built with a loop, so only printing it recurses.
    let error = js
        .eval("var nest = []; for (var i = 0; i < 200000; i++) { nest = [nest]; } JSON.stringify(nest)")
        .expect_err("too deep");
    assert_stack_overflow(&error);
}

#[test]
fn zero_stack_runs_nothing() {
    let mut js = Sandbox::new(Limits {
        stack_bytes: 0,
        ..Limits::default()
    })
    .expect("a sandbox");
    let error = js.eval("1 + 1").expect_err("no stack");
    assert_stack_overflow(&error);
}
