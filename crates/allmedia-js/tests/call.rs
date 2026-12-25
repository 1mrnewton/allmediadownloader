//! Calling functions a script defined earlier.

use allmedia_js::{JsError, Limits, Sandbox, Value};

fn sandbox() -> Sandbox {
    Sandbox::new(Limits::default()).expect("a sandbox")
}

#[test]
fn a_function_defined_by_one_eval_is_called_later_with_a_string() {
    let mut js = sandbox();
    js.eval("function shout(text) { return text.toUpperCase() + '!'; }")
        .expect("eval");
    let value = js.call("shout", &[Value::from("hello")]).expect("call");
    assert_eq!(value, Value::from("HELLO!"));
}

#[test]
fn a_function_is_called_with_an_array_argument() {
    let mut js = sandbox();
    js.run(
        "function total(numbers) { return numbers.reduce(function (a, b) { return a + b; }, 0); }",
    )
    .expect("run");
    let numbers = Value::Array(vec![Value::from(1), Value::from(2.5), Value::from(40)]);
    assert_eq!(
        js.call("total", &[numbers]).expect("call"),
        Value::Number(43.5)
    );
}

#[test]
fn a_function_is_called_with_a_string_and_an_array_together() {
    let mut js = sandbox();
    js.run("function pick(text, places) { return places.map(function (i) { return text[i]; }).join(''); }")
        .expect("run");
    let places = Value::Array(vec![Value::from(4), Value::from(0), Value::from(2)]);
    let value = js
        .call("pick", &[Value::from("abcde"), places])
        .expect("call");
    assert_eq!(value, Value::from("eac"));
}

#[test]
fn a_function_can_be_called_many_times_and_keeps_its_state() {
    let mut js = sandbox();
    js.run("var count = 0; function next() { count += 1; return count; }")
        .expect("run");
    for expected in 1..=5 {
        assert_eq!(js.call("next", &[]).expect("call"), Value::from(expected));
    }
}

#[test]
fn arguments_arrive_in_order_and_missing_ones_are_undefined() {
    let mut js = sandbox();
    js.run("function kinds(a, b, c) { return [typeof a, typeof b, typeof c, arguments.length]; }")
        .expect("run");
    let value = js
        .call("kinds", &[Value::from(1), Value::from("two")])
        .expect("call");
    assert_eq!(
        value,
        Value::Array(vec![
            Value::from("number"),
            Value::from("string"),
            Value::from("undefined"),
            Value::from(2),
        ])
    );
}

#[test]
fn every_way_of_declaring_a_function_can_be_called() {
    let mut js = sandbox();
    js.run(
        "function declared() { return 'function'; }
         var withVar = function () { return 'var'; };
         let withLet = function () { return 'let'; };
         const withConst = () => 'const';
         assigned = function () { return 'assigned'; };",
    )
    .expect("run");
    for (name, expected) in [
        ("declared", "function"),
        ("withVar", "var"),
        ("withLet", "let"),
        ("withConst", "const"),
        ("assigned", "assigned"),
    ] {
        assert_eq!(js.call(name, &[]).expect(name), Value::from(expected));
    }
}

#[test]
fn a_function_defined_later_replaces_the_earlier_one() {
    let mut js = sandbox();
    js.run("function version() { return 1; }").expect("run");
    js.run("function version() { return 2; }").expect("run");
    assert_eq!(js.call("version", &[]).expect("call"), Value::from(2));
}

#[test]
fn an_exception_in_the_function_carries_its_message_and_stack() {
    let mut js = sandbox();
    js.run("function inner() { throw new RangeError('out of range: 7'); } function outer() { inner(); }")
        .expect("run");
    match js.call("outer", &[]).expect_err("throws") {
        JsError::Exception {
            name,
            message,
            stack,
        } => {
            assert_eq!(name, "RangeError");
            assert_eq!(message, "out of range: 7");
            let inner = stack.find("at inner").expect("inner in the stack");
            let outer = stack.find("at outer").expect("outer in the stack");
            assert!(inner < outer, "{stack}");
        }
        other => panic!("expected an exception, got {other:?}"),
    }
}

#[test]
fn a_syntax_error_raised_inside_a_call_is_an_exception_not_a_syntax_error() {
    let mut js = sandbox();
    js.run("function parse(text) { return JSON.parse(text); }")
        .expect("run");
    let error = js
        .call("parse", &[Value::from("{ not json")])
        .expect_err("throws");
    assert!(
        matches!(&error, JsError::Exception { name, .. } if name == "SyntaxError"),
        "{error:?}"
    );
}

#[test]
fn a_name_that_is_not_defined_is_not_a_function() {
    let mut js = sandbox();
    assert_eq!(
        js.call("missing", &[]).expect_err("missing"),
        JsError::NotAFunction("missing".to_owned())
    );
}

#[test]
fn a_name_that_holds_something_else_is_not_a_function() {
    let mut js = sandbox();
    js.run("var number = 5; var object = { f: function () {} };")
        .expect("run");
    for name in ["number", "object", "undefined", "this", "null", "true"] {
        assert_eq!(
            js.call(name, &[]).expect_err(name),
            JsError::NotAFunction(name.to_owned())
        );
    }
}

#[test]
fn anything_but_a_plain_name_is_refused_without_being_evaluated() {
    let mut js = sandbox();
    js.run("var touched = false; function f() { return 1; }")
        .expect("run");
    for name in [
        "",
        " f",
        "f ",
        "f()",
        "f;touched=true",
        "touched=true",
        "(touched=true,f)",
        "object.f",
        "a b",
        "1f",
        "f\n",
        "f//",
        "\u{00e9}t\u{00e9}",
        "if",
        "function",
    ] {
        assert_eq!(
            js.call(name, &[]).expect_err(name),
            JsError::NotAFunction(name.to_owned()),
            "{name:?}"
        );
    }
    assert_eq!(js.eval("touched").expect("eval"), Value::Bool(false));
    let too_long = "f".repeat(257);
    assert_eq!(
        js.call(&too_long, &[]).expect_err("too long"),
        JsError::NotAFunction(too_long.clone())
    );
}

#[test]
fn names_may_use_dollar_and_underscore() {
    let mut js = sandbox();
    js.run("function $_a1$() { return 'ok'; } function _() { return 'underscore'; }")
        .expect("run");
    assert_eq!(js.call("$_a1$", &[]).expect("call"), Value::from("ok"));
    assert_eq!(js.call("_", &[]).expect("call"), Value::from("underscore"));
}

#[test]
fn the_sandbox_works_after_a_failed_call() {
    let mut js = sandbox();
    js.run("function fail() { throw new Error('once'); } function fine() { return 'fine'; }")
        .expect("run");
    js.call("fail", &[]).expect_err("throws");
    js.call("missing", &[]).expect_err("missing");
    assert_eq!(js.call("fine", &[]).expect("call"), Value::from("fine"));
}

#[test]
fn a_built_in_global_function_can_be_called() {
    let mut js = sandbox();
    assert_eq!(
        js.call("parseInt", &[Value::from("42px")]).expect("call"),
        Value::from(42)
    );
    assert_eq!(
        js.call("encodeURIComponent", &[Value::from("a b&c")])
            .expect("call"),
        Value::from("a%20b%26c")
    );
}
