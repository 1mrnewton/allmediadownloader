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

/// Waits until no thread is counted any more. The deadline only ends a test
/// that hangs.
fn wait_for_the_last_one() {
    let started = Instant::now();
    while Sandbox::runaway_threads() != 0 {
        let waited = started.elapsed();
        assert!(waited < Duration::from_secs(300), "it never finished");
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn a_thread_left_behind_is_counted_until_it_finishes() {
    assert_eq!(Sandbox::runaway_threads(), 0);

    // The engine gets to a script it can stop within a tenth of a second,
    // unless the machine is very busy. Then it gets another try.
    assert!(
        (0..20).any(|_| leaves_nothing_behind()),
        "the engine never stopped the script in time"
    );

    // Nothing outside the sandbox can tell a script to end, so this one goes
    // by the clock. Two seconds are more than ten times what the test needs
    // of them. Should the machine be slower than that, it gets a second try.
    let tries = [2, 30].map(Duration::from_secs);
    assert!(
        tries.into_iter().any(is_counted_while_it_runs),
        "the caller was not released before the script had ended"
    );
}

/// Runs a script the engine stops itself, and checks that its thread is not
/// counted. `false` if the engine may not have got to it in time: then the
/// thread was left behind for a moment, and rightly counted.
fn leaves_nothing_behind() -> bool {
    let limit = Duration::from_millis(200);
    let mut js = sandbox(limit);
    let started = Instant::now();
    assert_eq!(js.eval("for (;;) {}"), Err(JsError::TimeLimit));
    let left_behind = Sandbox::runaway_threads();
    // The caller gives the engine half as long again as the limit.
    let is_stopped = started.elapsed() < limit * 3 / 2;
    if is_stopped {
        assert_eq!(left_behind, 0);
    }
    wait_for_the_last_one();
    is_stopped
}

/// Leaves a script behind that goes on for `time`, looks at the count, and
/// waits for the script to end. `false` if that may have happened before the
/// count was read, which then says nothing.
fn is_counted_while_it_runs(time: Duration) -> bool {
    // One search the engine does not interrupt looks for a long piece of text
    // that is almost there, in a longer one: a fraction of a second. The
    // engine looks at its clock only after thousands of them. The caller is
    // released all the same.
    let script = format!(
        "var end = Date.now() + {};
         var hay = 'a'.repeat(200000), needle = 'a'.repeat(100000) + 'b';
         while (Date.now() < end) hay.indexOf(needle);",
        time.as_millis()
    );
    let limit = Duration::from_millis(100);
    let mut js = sandbox(limit);
    let started = Instant::now();
    let error = js.eval(&script).expect_err("the caller is released");
    assert!(started.elapsed() >= limit, "released early");
    assert_eq!(error, JsError::TimeLimit);
    assert!(js.is_poisoned());
    let left_behind = Sandbox::runaway_threads();

    // Neither dropping the sandbox nor a new one waits for the thread.
    drop(js);
    let mut fresh = sandbox(Duration::from_secs(120));
    assert_eq!(fresh.eval("1 + 1").expect("eval"), Value::from(2));
    let still_there = Sandbox::runaway_threads();

    // The script began after `started`, so until then it cannot have ended.
    let is_running = started.elapsed() < time;
    if is_running {
        assert_eq!((left_behind, still_there), (1, 1));
    }
    // It ends on its own, and the thread with it.
    wait_for_the_last_one();
    is_running
}
