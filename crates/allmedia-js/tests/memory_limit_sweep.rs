//! Running out of memory is reported as the memory limit wherever the limit
//! happens to fall.
//!
//! Where exactly a script runs out decides what the engine can still do
//! about it: with a little room left it builds an error with a message, with
//! less an error without one, with none it throws a bare `null`. One fixed
//! limit only ever meets one of these, so every script here is run under a
//! thousand limits a few hundred bytes apart.
//!
//! The scripts allocate in the ordinary ways. What the sweeps show is that
//! the bound works for those, not that no script can break it (see
//! `known_abort.rs`).

use std::time::Duration;

use allmedia_js::{JsError, Limits, Sandbox};

/// The smallest limit tried. The engine's own built-in objects take about
/// this much, so below it a script cannot even be loaded.
const SMALLEST: usize = 96 * 1024;

/// How many limits each script is run under.
const LIMITS: usize = 1000;

/// The distance between two limits. Odd, so the limits fall on every
/// position inside the engine's allocation sizes.
const STEP: usize = 331;

fn limits() -> impl Iterator<Item = usize> {
    (0..LIMITS).map(|index| SMALLEST + index * STEP)
}

fn sandbox(memory_bytes: usize) -> Sandbox {
    Sandbox::new(Limits {
        memory_bytes,
        time_per_call: Duration::from_secs(120),
        ..Limits::default()
    })
    .expect("a sandbox")
}

/// Runs `source`, which never stops allocating, under every limit, and
/// accepts one outcome only: the memory limit, and a poisoned sandbox after.
fn assert_always_the_memory_limit(source: &str) {
    let mut wrong = Vec::new();
    for memory_bytes in limits() {
        let mut js = sandbox(memory_bytes);
        let first = js.eval(source);
        let second = js.eval("1 + 1");
        if first != Err(JsError::MemoryLimit)
            || second != Err(JsError::Poisoned)
            || !js.is_poisoned()
        {
            wrong.push((memory_bytes, first, second));
        }
    }
    assert!(
        wrong.is_empty(),
        "{} of {LIMITS} limits gave something else, the first: {:?}\n{source}",
        wrong.len(),
        wrong.first()
    );
}

#[test]
fn an_array_of_strings_ends_at_the_limit_wherever_it_falls() {
    assert_always_the_memory_limit("var all = []; for (;;) { all.push('item ' + all.length); }");
}

#[test]
fn an_object_filled_with_objects_ends_at_the_limit_wherever_it_falls() {
    assert_always_the_memory_limit(
        "var bag = {}; for (var i = 0; ; i++) { bag['key' + i] = { index: i }; }",
    );
}

#[test]
fn a_map_filled_with_arrays_ends_at_the_limit_wherever_it_falls() {
    assert_always_the_memory_limit(
        "var map = new Map(); for (var i = 0; ; i++) { map.set('key' + i, [i]); }",
    );
}

#[test]
fn values_of_many_kinds_end_at_the_limit_wherever_it_falls() {
    assert_always_the_memory_limit(
        "var all = [];
         for (var i = 0; ; i++) {
             all.push(
                 new Uint8Array(i % 5000),
                 10n ** BigInt(i % 300),
                 new Proxy({}, {}),
                 Symbol('symbol ' + i),
                 new Date(i).toString()
             );
         }",
    );
}

#[test]
fn closures_and_text_end_at_the_limit_wherever_it_falls() {
    assert_always_the_memory_limit(
        "var all = [];
         function keep(n) { return function () { return 'kept ' + n; }; }
         for (var i = 0; ; i++) { all.push(keep(i), keep(i)().split(' ')); }",
    );
}

#[test]
fn a_chain_of_promise_callbacks_ends_at_the_limit_wherever_it_falls() {
    assert_always_the_memory_limit(
        "var all = [];
         (function next() {
             all.push({ index: all.length });
             Promise.resolve().then(next);
         })();
         'returned'",
    );
}

#[test]
fn an_async_loop_ends_at_the_limit_wherever_it_falls() {
    assert_always_the_memory_limit(
        "var all = [];
         (async function () {
             for (;;) { all.push(await ('item ' + all.length)); }
         })();
         'returned'",
    );
}

#[test]
fn a_function_called_later_ends_at_the_limit_wherever_it_falls() {
    let mut wrong = Vec::new();
    for memory_bytes in limits() {
        let mut js = sandbox(memory_bytes);
        // Under the smallest limits there is no room to load the script;
        // that is the memory limit too.
        let loaded = js.run(
            "function fill(prefix) {
                 var all = [];
                 for (;;) { all.push({ name: prefix + all.length }); }
             }",
        );
        let called = js.call("fill", &["item ".into()]);
        let outcome = loaded.map(|()| called.clone());
        let ended_at_the_limit = match &outcome {
            Ok(called) => *called == Err(JsError::MemoryLimit),
            Err(loading) => *loading == JsError::MemoryLimit && called == Err(JsError::Poisoned),
        };
        if !ended_at_the_limit || !js.is_poisoned() {
            wrong.push((memory_bytes, outcome));
        }
    }
    assert!(
        wrong.is_empty(),
        "{} of {LIMITS} limits gave something else, the first: {:?}",
        wrong.len(),
        wrong.first()
    );
}
