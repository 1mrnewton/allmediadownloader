//! A script that does not finish is stopped by the time limit.

use std::time::{Duration, Instant};

use allmedia_js::{JsError, Limits, Sandbox};

const LIMIT: Duration = Duration::from_millis(250);

fn sandbox() -> Sandbox {
    Sandbox::new(Limits {
        time_per_call: LIMIT,
        ..Limits::default()
    })
    .expect("a sandbox")
}

/// Runs `source`, which must never finish on its own, and checks that it is
/// stopped with the time-limit error after the limit and within about twice
/// the limit.
fn assert_stopped(source: &str) {
    let mut js = sandbox();
    let started = Instant::now();
    let error = js.eval(source).expect_err("the script must be stopped");
    let took = started.elapsed();
    assert_eq!(error, JsError::TimeLimit, "{source}");
    assert!(took >= LIMIT, "stopped early, after {took:?}: {source}");
    assert!(took < LIMIT * 2, "stopped late, after {took:?}: {source}");
}

#[test]
fn an_endless_loop_is_stopped() {
    assert_stopped("for (;;) {}");
}

#[test]
fn an_endless_loop_ends_within_the_limit_and_half_as_long_again() {
    // The promise to the caller: the answer comes no later than half as
    // long again as the limit after the limit. A loop is stopped by the
    // engine itself, right at the limit, so with a limit of one second the
    // half second on top is room to spare on a busy machine.
    let limit = Duration::from_secs(1);
    let mut js = Sandbox::new(Limits {
        time_per_call: limit,
        ..Limits::default()
    })
    .expect("a sandbox");
    let started = Instant::now();
    let error = js.eval("for (;;) {}").expect_err("the loop never ends");
    let took = started.elapsed();
    assert_eq!(error, JsError::TimeLimit);
    assert!(took >= limit, "stopped early, after {took:?}");
    assert!(took < limit + limit / 2, "stopped late, after {took:?}");
    assert!(js.is_poisoned());
}

#[test]
fn an_endless_while_loop_that_does_work_is_stopped() {
    assert_stopped("var n = 0; while (true) { n = (n * 31 + 7) % 1000003; }");
}

#[test]
fn a_loop_that_swallows_every_error_is_stopped() {
    assert_stopped("for (;;) { try { throw new Error('again'); } catch (error) {} }");
}

#[test]
fn a_loop_cannot_catch_the_stop() {
    assert_stopped("try { for (;;) {} } catch (error) { for (;;) {} }");
}

#[test]
fn a_finally_block_cannot_outlive_the_stop() {
    assert_stopped("try { for (;;) {} } finally { for (;;) {} }");
}

#[test]
fn endless_recursion_that_catches_its_overflow_is_stopped() {
    assert_stopped("function again() { try { again(); } catch (error) {} again(); } again();");
}

#[test]
fn a_built_in_walking_a_huge_array_like_is_stopped() {
    assert_stopped("Array.prototype.includes.call({ length: 2 ** 53 - 1 }, 1)");
}

#[test]
fn a_regular_expression_that_backtracks_forever_is_stopped() {
    assert_stopped("/^(a+)+$/.test('a'.repeat(40) + 'b')");
}

#[test]
fn an_endless_chain_of_promise_callbacks_is_stopped() {
    assert_stopped("function again() { Promise.resolve().then(again); } again();");
}

#[test]
fn a_promise_callback_that_never_returns_is_stopped() {
    assert_stopped("Promise.resolve().then(function () { for (;;) {} }); 'queued'");
}

#[test]
fn a_getter_that_never_returns_is_stopped_while_the_result_is_read() {
    assert_stopped("({ get trap() { for (;;) {} } })");
}

#[test]
fn the_caller_is_released_even_when_the_engine_cannot_stop_the_script() {
    // Searching a long string for a long piece of text that is almost there
    // is one single built-in operation, and the engine does not look at the
    // clock inside it. This one runs for most of a second. The caller must
    // not wait for it.
    let mut js = sandbox();
    let started = Instant::now();
    let error = js
        .eval("var hay = 'a'.repeat(400000); hay.indexOf('a'.repeat(200000) + 'b')")
        .expect_err("the caller must be released");
    let took = started.elapsed();
    assert_eq!(error, JsError::TimeLimit);
    assert!(took >= LIMIT, "released early, after {took:?}");
    assert!(took < LIMIT * 2, "released late, after {took:?}");
    assert!(js.is_poisoned());
}

#[test]
fn zero_time_stops_a_script_that_loops() {
    let mut js = Sandbox::new(Limits {
        time_per_call: Duration::ZERO,
        ..Limits::default()
    })
    .expect("a sandbox");
    assert_eq!(
        js.eval("for (;;) {}").expect_err("stop"),
        JsError::TimeLimit
    );
}

#[test]
fn a_script_that_finishes_in_time_is_not_touched() {
    let mut js = sandbox();
    let value = js
        .eval("var n = 0; for (var i = 0; i < 100000; i++) { n += i; } n")
        .expect("eval");
    assert_eq!(value.as_f64(), Some(4_999_950_000.0));
}

#[test]
fn each_call_gets_the_full_time() {
    let mut js = sandbox();
    // Three calls of roughly a third of the limit each: together they take
    // longer than the limit, yet none of them is stopped.
    let busy = "var until = Date.now() + 90; while (Date.now() < until) {} true";
    for _ in 0..3 {
        assert_eq!(js.eval(busy).expect("eval").as_bool(), Some(true));
    }
}
