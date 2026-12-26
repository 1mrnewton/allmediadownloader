//! A script has the language and nothing else: no files, no network, no
//! process, no modules, no clock beyond `Date`.

use std::time::Duration;

use allmedia_js::{JsError, Limits, Sandbox, Value};

fn sandbox() -> Sandbox {
    Sandbox::new(Limits::default()).expect("a sandbox")
}

/// Every name a script can see on the global object. Kept as an exact list
/// on purpose: if an engine update adds a global, this test fails and the
/// new name gets looked at before it ships.
const GLOBALS: &[&str] = &[
    "AggregateError",
    "Array",
    "ArrayBuffer",
    "AsyncDisposableStack",
    "Atomics",
    "BigInt",
    "BigInt64Array",
    "BigUint64Array",
    "Boolean",
    "DataView",
    "Date",
    "DisposableStack",
    "Error",
    "EvalError",
    "FinalizationRegistry",
    "Float16Array",
    "Float32Array",
    "Float64Array",
    "Function",
    "Infinity",
    "Int16Array",
    "Int32Array",
    "Int8Array",
    "InternalError",
    "Iterator",
    "JSON",
    "Map",
    "Math",
    "NaN",
    "Number",
    "Object",
    "Promise",
    "Proxy",
    "RangeError",
    "ReferenceError",
    "Reflect",
    "RegExp",
    "Set",
    "SharedArrayBuffer",
    "String",
    "SuppressedError",
    "Symbol",
    "SyntaxError",
    "TypeError",
    "URIError",
    "Uint16Array",
    "Uint32Array",
    "Uint8Array",
    "Uint8ClampedArray",
    "WeakMap",
    "WeakRef",
    "WeakSet",
    "decodeURI",
    "decodeURIComponent",
    "encodeURI",
    "encodeURIComponent",
    "escape",
    "eval",
    "globalThis",
    "isFinite",
    "isNaN",
    "parseFloat",
    "parseInt",
    "queueMicrotask",
    "undefined",
    "unescape",
];

/// Names a script might hope to find because some other host provides them.
const ABSENT: &[&str] = &[
    "require",
    "module",
    "exports",
    "fetch",
    "XMLHttpRequest",
    "WebSocket",
    "process",
    "std",
    "os",
    "bjson",
    "Deno",
    "Bun",
    "navigator",
    "window",
    "self",
    "document",
    "console",
    "print",
    "performance",
    "setTimeout",
    "setInterval",
    "setImmediate",
    "scriptArgs",
    "loadScript",
    "readFile",
    "Worker",
    "gc",
];

#[test]
fn the_global_object_holds_exactly_the_languages_own_names() {
    let mut js = sandbox();
    let names = js
        .eval("Object.getOwnPropertyNames(globalThis).sort()")
        .expect("eval");
    let names: Vec<&str> = names
        .as_array()
        .expect("an array")
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert_eq!(names, GLOBALS);
}

#[test]
fn the_global_object_has_one_symbol_key_and_a_plain_prototype() {
    let mut js = sandbox();
    // The one symbol is the label `Object.prototype.toString` prints.
    assert_eq!(
        js.eval(
            "Object.getOwnPropertySymbols(globalThis).map(function (key) {
                 return String(key) + ' = ' + String(globalThis[key]);
             })"
        )
        .expect("eval"),
        Value::Array(vec![Value::from("Symbol(Symbol.toStringTag) = global")])
    );
    assert_eq!(
        js.eval("Object.getPrototypeOf(globalThis) === Object.prototype")
            .expect("eval"),
        Value::Bool(true)
    );
}

/// Every name a script can see on the `Error` function itself. An exact list
/// for the same reason as [`GLOBALS`]: the engine has put settings of its own
/// here before.
const ON_ERROR: &[&str] = &[
    "captureStackTrace",
    "isError",
    "length",
    "name",
    "prototype",
];

/// The two settings the engine adds to `Error` and the sandbox takes away.
/// Both are accessors that store what a script assigns inside the engine.
const ENGINE_SETTINGS: &[&str] = &["prepareStackTrace", "stackTraceLimit"];

/// Every kind of error a script can name.
const ERROR_KINDS: &[&str] = &[
    "Error",
    "AggregateError",
    "EvalError",
    "InternalError",
    "RangeError",
    "ReferenceError",
    "SuppressedError",
    "SyntaxError",
    "TypeError",
    "URIError",
];

#[test]
fn the_error_function_holds_no_setting_of_the_engine() {
    let mut js = sandbox();
    let names = js
        .eval("Object.getOwnPropertyNames(Error).sort()")
        .expect("eval");
    let names: Vec<&str> = names
        .as_array()
        .expect("an array")
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert_eq!(names, ON_ERROR);
    assert_eq!(
        js.eval("Object.getOwnPropertySymbols(Error).length"),
        Ok(Value::Number(0.0))
    );
    for setting in ENGINE_SETTINGS {
        assert_eq!(
            js.eval(&format!(
                "Object.getOwnPropertyDescriptor(Error, '{setting}')"
            )),
            Ok(Value::Undefined),
            "{setting}"
        );
        // The other kinds of error inherit from `Error` what it has.
        for kind in ERROR_KINDS {
            assert_eq!(
                js.eval(&format!("typeof {kind}.{setting}")),
                Ok(Value::from("undefined")),
                "{kind}.{setting}"
            );
            assert_eq!(
                js.eval(&format!("'{setting}' in {kind}")),
                Ok(Value::Bool(false)),
                "{kind}.{setting}"
            );
        }
    }
}

#[test]
fn a_stack_trace_limit_a_script_sets_is_a_property_the_engine_never_reads() {
    let mut js = sandbox();
    // Thirty calls deep, the engine lists ten of them: its own limit.
    js.run(
        "function linesAt(depth) {
             return depth ? linesAt(depth - 1) : new Error('deep').stack.trim().split('\\n').length;
         }",
    )
    .expect("run");
    assert_eq!(js.eval("linesAt(30)"), Ok(Value::Number(10.0)));
    // Assigning makes a property like any other.
    assert_eq!(
        js.eval(
            "Error.stackTraceLimit = 0;
             JSON.stringify(Object.getOwnPropertyDescriptor(Error, 'stackTraceLimit'))"
        ),
        Ok(Value::from(
            r#"{"value":0,"writable":true,"enumerable":true,"configurable":true}"#
        ))
    );
    assert_eq!(js.eval("linesAt(30)"), Ok(Value::Number(10.0)));
    // The engine would turn its own limit into a number for every error it
    // builds, which runs the `valueOf` of an object stored there, in the
    // middle of building the error. Nothing asks this object for its value.
    js.run(
        "var asked = 0;
         Error.stackTraceLimit = { valueOf: function () { asked++; return 2; } };",
    )
    .expect("run");
    assert_eq!(js.eval("linesAt(30)"), Ok(Value::Number(10.0)));
    assert!(js.eval("null.missing").is_err());
    assert_eq!(js.eval("asked"), Ok(Value::Number(0.0)));
}

#[test]
fn host_names_are_undefined() {
    let mut js = sandbox();
    for name in ABSENT {
        let kind = js.eval(&format!("typeof {name}")).expect(name);
        assert_eq!(kind, Value::from("undefined"), "{name}");
        let on_global = js.eval(&format!("'{name}' in globalThis")).expect(name);
        assert_eq!(on_global, Value::Bool(false), "{name}");
    }
}

#[test]
fn using_a_host_name_throws() {
    let mut js = sandbox();
    for source in [
        "require('fs')",
        "fetch('https://example.com/')",
        "new XMLHttpRequest()",
        "process.exit(1)",
        "process.env",
        "std.open('/etc/passwd', 'r')",
        "os.exec(['ls'])",
        "Deno.readTextFileSync('/etc/passwd')",
        "console.log('x')",
        "setTimeout(function () {}, 0)",
        "performance.now()",
    ] {
        let error = js.eval(source).expect_err(source);
        assert!(
            matches!(&error, JsError::Exception { name, .. } if name == "ReferenceError"),
            "{source}: {error:?}"
        );
    }
}

#[test]
fn dynamic_import_is_refused() {
    let mut js = sandbox();
    for module in [
        "fs",
        "std",
        "os",
        "./local.js",
        "/etc/passwd",
        "https://example.com/x.js",
    ] {
        js.run(&format!(
            "var outcome = 'pending';
             import('{module}').then(
                 function () {{ outcome = 'loaded'; }},
                 function (error) {{ outcome = 'refused: ' + error.name; }}
             );"
        ))
        .expect("run");
        assert_eq!(
            js.eval("outcome").expect("eval"),
            Value::from("refused: ReferenceError"),
            "{module}"
        );
    }
}

#[test]
fn import_and_export_statements_are_syntax_errors() {
    let mut js = sandbox();
    for source in [
        "import fs from 'fs';",
        "import * as std from 'std';",
        "import { exec } from 'os';",
        "import 'os';",
        "export const a = 1;",
        "export default 1;",
        "import.meta.url",
    ] {
        let error = js.eval(source).expect_err(source);
        assert!(
            matches!(error, JsError::Syntax { .. }),
            "{source}: {error:?}"
        );
    }
}

#[test]
fn the_usual_ways_to_reach_the_global_object_all_give_the_same_one() {
    let mut js = sandbox();
    for source in [
        "this === globalThis",
        "Function('return this')() === globalThis",
        "(function () { return this; })() === globalThis",
        "(0, eval)('this') === globalThis",
        "(function () {}).constructor('return globalThis')() === globalThis",
        "new Function('return typeof require + typeof process + typeof std')() === 'undefinedundefinedundefined'",
        "(async function () {}).constructor('return typeof fetch')() instanceof Promise",
    ] {
        assert_eq!(
            js.eval(source).expect(source),
            Value::Bool(true),
            "{source}"
        );
    }
}

#[test]
fn atomics_wait_cannot_block_the_thread() {
    let mut js = sandbox();
    let error = js
        .eval("Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0)")
        .expect_err("must not block");
    assert!(
        matches!(&error, JsError::Exception { name, .. } if name == "TypeError"),
        "{error:?}"
    );
}

#[test]
fn date_is_the_only_clock() {
    let mut js = sandbox();
    let now = js
        .eval("Date.now()")
        .expect("eval")
        .as_f64()
        .expect("a number");
    // After 2025-01-01, in milliseconds.
    assert!(now > 1_735_689_600_000.0, "{now}");
    assert_eq!(
        js.eval("typeof performance").expect("eval"),
        Value::from("undefined")
    );
}

#[test]
fn a_script_cannot_remove_the_limits_from_inside() {
    let mut js = Sandbox::new(Limits {
        // Enough for the first script on a busy machine; the second never ends.
        time_per_call: Duration::from_secs(2),
        ..Limits::default()
    })
    .expect("a sandbox");
    // Nothing in the language reaches the engine's settings; replacing every
    // global it can touch changes nothing about what the host enforces.
    js.run(
        "for (var name of Object.getOwnPropertyNames(globalThis)) {
             try { globalThis[name] = undefined; } catch (error) {}
         }",
    )
    .expect("run");
    assert_eq!(
        js.eval("for (;;) {}").expect_err("stop"),
        JsError::TimeLimit
    );
}
