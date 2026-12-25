//! A script the engine cannot stop in time is counted until its thread ends.
//!
//! This file holds one test on purpose: the count is for the whole process.

use std::time::{Duration, Instant};

use allmedia_js::{JsError, Limits, Sandbox, Value};

#[test]
fn a_thread_left_behind_is_counted_until_it_finishes() {
    let limits = Limits {
        time_per_call: Duration::from_millis(100),
        ..Limits::default()
    };
    assert_eq!(Sandbox::runaway_threads(), 0);

    // A script the engine stops itself leaves nothing behind.
    let mut stopped = Sandbox::new(limits).expect("a sandbox");
    assert_eq!(
        stopped.eval("for (;;) {}").expect_err("stop"),
        JsError::TimeLimit
    );
    assert_eq!(Sandbox::runaway_threads(), 0);

    // One search the engine does not interrupt, most of a second long.
    let mut js = Sandbox::new(limits).expect("a sandbox");
    let error = js
        .eval("var hay = 'a'.repeat(400000); hay.indexOf('a'.repeat(200000) + 'b')")
        .expect_err("the caller is released");
    assert_eq!(error, JsError::TimeLimit);
    assert_eq!(Sandbox::runaway_threads(), 1);

    // Dropping the sandbox does not wait for the thread.
    let before_drop = Instant::now();
    drop(js);
    assert!(before_drop.elapsed() < Duration::from_millis(50));

    // New sandboxes work while the old thread is still busy.
    let mut fresh = Sandbox::new(limits).expect("a sandbox");
    assert_eq!(fresh.eval("1 + 1").expect("eval"), Value::from(2));

    // The search ends on its own, and the thread with it.
    let deadline = Instant::now() + Duration::from_secs(30);
    while Sandbox::runaway_threads() != 0 {
        assert!(Instant::now() < deadline, "the thread never finished");
        std::thread::sleep(Duration::from_millis(10));
    }
}
