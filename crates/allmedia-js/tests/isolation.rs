//! Two sandboxes share nothing.

use std::time::Duration;

use allmedia_js::{JsError, Limits, Sandbox, Value};

/// With time to spare: only one script here never ends.
fn sandbox() -> Sandbox {
    Sandbox::new(Limits {
        time_per_call: Duration::from_secs(120),
        ..Limits::default()
    })
    .expect("a sandbox")
}

#[test]
fn a_global_set_in_one_sandbox_is_absent_in_another() {
    let mut first = sandbox();
    let mut second = sandbox();
    first
        .run("var secret = 'only here'; function helper() { return secret; }")
        .expect("run");

    assert_eq!(
        first.eval("secret").expect("eval"),
        Value::from("only here")
    );
    assert_eq!(
        second.eval("typeof secret").expect("eval"),
        Value::from("undefined")
    );
    assert_eq!(
        second.eval("typeof helper").expect("eval"),
        Value::from("undefined")
    );
    assert_eq!(
        second.call("helper", &[]).expect_err("absent"),
        JsError::NotAFunction("helper".to_owned())
    );
}

#[test]
fn the_same_name_holds_different_values_in_different_sandboxes() {
    let mut first = sandbox();
    let mut second = sandbox();
    first.run("var who = 'first';").expect("run");
    second.run("var who = 'second';").expect("run");
    assert_eq!(first.eval("who").expect("eval"), Value::from("first"));
    assert_eq!(second.eval("who").expect("eval"), Value::from("second"));
}

#[test]
fn changes_to_built_in_objects_stay_in_their_sandbox() {
    let mut first = sandbox();
    let mut second = sandbox();
    first
        .run(
            "Array.prototype.marked = true;
             Object.prototype.leak = 'leaked';
             String.prototype.toUpperCase = function () { return 'hijacked'; };
             JSON.parse = function () { return 'hijacked'; };
             globalThis.Math = null;",
        )
        .expect("run");

    assert_eq!(second.eval("[].marked").expect("eval"), Value::Undefined);
    assert_eq!(second.eval("({}).leak").expect("eval"), Value::Undefined);
    assert_eq!(
        second.eval("'abc'.toUpperCase()").expect("eval"),
        Value::from("ABC")
    );
    assert_eq!(
        second.eval("JSON.parse('[1]')[0]").expect("eval"),
        Value::from(1)
    );
    assert_eq!(second.eval("Math.max(1, 2)").expect("eval"), Value::from(2));
}

#[test]
fn a_sandbox_created_later_starts_clean() {
    let mut first = sandbox();
    first
        .run("var left_behind = 1; Object.prototype.left_behind = 1;")
        .expect("run");
    drop(first);
    let mut later = sandbox();
    assert_eq!(
        later.eval("typeof left_behind").expect("eval"),
        Value::from("undefined")
    );
    assert_eq!(
        later.eval("({}).left_behind").expect("eval"),
        Value::Undefined
    );
}

#[test]
fn a_value_passed_between_sandboxes_is_a_copy() {
    let mut first = sandbox();
    let mut second = sandbox();
    let value = first
        .eval("var shared = { list: [1, 2] }; shared")
        .expect("eval");
    second
        .run("function grow(o) { o.list.push(3); return o.list.length; }")
        .expect("run");
    assert_eq!(second.call("grow", &[value]).expect("call"), Value::from(3));
    // The first sandbox's object is untouched.
    assert_eq!(
        first.eval("shared.list.length").expect("eval"),
        Value::from(2)
    );
}

#[test]
fn poisoning_one_sandbox_leaves_the_other_alone() {
    let mut first = Sandbox::new(Limits {
        time_per_call: Duration::from_millis(250),
        ..Limits::default()
    })
    .expect("a sandbox");
    let mut second = sandbox();
    second.run("var alive = 'yes';").expect("run");
    assert_eq!(
        first.eval("for (;;) {}").expect_err("stop"),
        JsError::TimeLimit
    );
    assert!(first.is_poisoned());
    assert!(!second.is_poisoned());
    assert_eq!(second.eval("alive").expect("eval"), Value::from("yes"));
}

#[test]
fn one_sandbox_running_out_of_memory_leaves_the_other_its_own() {
    let small = Limits {
        memory_bytes: 4 * 1024 * 1024,
        time_per_call: Duration::from_secs(120),
        ..Limits::default()
    };
    let mut first = Sandbox::new(small).expect("a sandbox");
    let mut second = Sandbox::new(small).expect("a sandbox");
    let error = first.eval("var all = []; for (;;) { all.push('item ' + all.length); }");
    assert_eq!(error.expect_err("stop"), JsError::MemoryLimit);
    // The second still has its whole allowance.
    let length = second
        .eval("var text = 'x'.repeat(2 * 1024 * 1024); text.length")
        .expect("eval");
    assert_eq!(length, Value::from(2 * 1024 * 1024));
}

#[test]
fn many_sandboxes_run_side_by_side_on_their_own_threads() {
    let workers: Vec<_> = (0..8)
        .map(|index| {
            std::thread::spawn(move || {
                let mut js = sandbox();
                js.run(&format!(
                    "var mine = {index}; function plus(n) {{ return mine + n; }}"
                ))
                .expect("run");
                (0..50)
                    .map(|n| js.call("plus", &[Value::from(n)]).expect("call"))
                    .collect::<Vec<_>>()
            })
        })
        .collect();
    for (index, worker) in workers.into_iter().enumerate() {
        let results = worker.join().expect("join");
        let expected: Vec<Value> = (0..50).map(|n| Value::from(index as i32 + n)).collect();
        assert_eq!(results, expected);
    }
}

#[test]
fn a_sandbox_moves_to_another_thread_between_calls() {
    let mut js = sandbox();
    js.run("var count = 1;").expect("run");
    let mut js = std::thread::spawn(move || {
        js.run("count += 1;").expect("run");
        js
    })
    .join()
    .expect("join");
    assert_eq!(js.eval("count").expect("eval"), Value::from(2));
}
