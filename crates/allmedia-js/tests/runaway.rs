//! A script the engine cannot stop in time is counted until its thread ends.
//!
//! This file holds one test on purpose: the count is for the whole process.

use std::time::{Duration, Instant};

use allmedia_js::{JsError, Limits, Sandbox, Value};

fn sandbox(time_per_call: Duration) -> Sandbox {
    Sandbox::new(Limits {
        time_per_call,
        ..Limits::default()
    })
    .expect("a sandbox")
}

#[test]
fn a_thread_left_behind_is_counted_until_it_finishes() {
    assert_eq!(Sandbox::runaway_threads(), 0);

    // A script the engine stops itself leaves nothing behind. The caller
    // gives the engine half as long again as the limit: with two seconds,
    // that is a second in which a busy machine must get to it.
    let mut stopped = sandbox(Duration::from_secs(2));
    assert_eq!(
        stopped.eval("for (;;) {}").expect_err("stop"),
        JsError::TimeLimit
    );
    assert_eq!(Sandbox::runaway_threads(), 0);

    // One search the engine does not interrupt: it looks for a long piece of
    // text that is almost there, in a longer one, which takes seconds. The
    // caller is released all the same.
    let limit = Duration::from_millis(100);
    let mut js = sandbox(limit);
    let started = Instant::now();
    let error = js
        .eval("var hay = 'a'.repeat(900000); hay.indexOf('a'.repeat(450000) + 'b')")
        .expect_err("the caller is released");
    assert!(started.elapsed() >= limit, "released early");
    assert_eq!(error, JsError::TimeLimit);
    assert!(js.is_poisoned());
    // Before the search is over, that is: its thread is still at it.
    assert_eq!(Sandbox::runaway_threads(), 1);

    // Neither dropping the sandbox nor a new one waits for the thread.
    drop(js);
    let mut fresh = sandbox(Duration::from_secs(120));
    assert_eq!(fresh.eval("1 + 1").expect("eval"), Value::from(2));
    assert_eq!(Sandbox::runaway_threads(), 1);

    // The search ends on its own, and the thread with it. The deadline only
    // ends a test that hangs.
    let released = Instant::now();
    while Sandbox::runaway_threads() != 0 {
        let waited = released.elapsed();
        assert!(waited < Duration::from_secs(300), "it never finished");
        std::thread::sleep(Duration::from_millis(10));
    }
    println!("the thread went on for {:?}", released.elapsed());
}
