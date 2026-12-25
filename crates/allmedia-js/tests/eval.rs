//! Loading scripts and reading their last value.

use allmedia_js::{JsError, Limits, Sandbox, Value};

fn sandbox() -> Sandbox {
    Sandbox::new(Limits::default()).expect("a sandbox")
}

#[test]
fn arithmetic_gives_a_number() {
    let mut js = sandbox();
    assert_eq!(js.eval("1 + 2 * 3").expect("eval"), Value::Number(7.0));
    assert_eq!(js.eval("7 / 2").expect("eval"), Value::Number(3.5));
    assert_eq!(
        js.eval("2 ** 10 % 1000").expect("eval"),
        Value::Number(24.0)
    );
    assert_eq!(
        js.eval("Math.max(3, 9, 4)").expect("eval"),
        Value::Number(9.0)
    );
}

#[test]
fn string_work_gives_a_string() {
    let mut js = sandbox();
    assert_eq!(
        js.eval("'all' + ' ' + 'media'").expect("eval"),
        Value::from("all media")
    );
    assert_eq!(
        js.eval("'abc'.toUpperCase()").expect("eval"),
        Value::from("ABC")
    );
    assert_eq!(
        js.eval("'a-b-c'.split('-').reverse().join('+')")
            .expect("eval"),
        Value::from("c+b+a")
    );
    assert_eq!(
        js.eval("'x'.repeat(3).length").expect("eval"),
        Value::Number(3.0)
    );
}

#[test]
fn the_other_plain_kinds_come_back_as_themselves() {
    let mut js = sandbox();
    assert_eq!(js.eval("undefined").expect("eval"), Value::Undefined);
    assert_eq!(js.eval("null").expect("eval"), Value::Null);
    assert_eq!(js.eval("1 < 2").expect("eval"), Value::Bool(true));
    assert_eq!(
        js.eval("[1, 'two', [3]]").expect("eval"),
        Value::Array(vec![
            Value::from(1),
            Value::from("two"),
            Value::Array(vec![Value::from(3)])
        ])
    );
    assert_eq!(
        js.eval("({ a: 1, b: { c: true } })").expect("eval"),
        Value::Object(vec![
            ("a".to_owned(), Value::from(1)),
            (
                "b".to_owned(),
                Value::Object(vec![("c".to_owned(), Value::Bool(true))])
            ),
        ])
    );
}

#[test]
fn a_script_with_only_declarations_has_no_value() {
    let mut js = sandbox();
    assert_eq!(
        js.eval("var a = 1; function f() { return a; }")
            .expect("eval"),
        Value::Undefined
    );
}

#[test]
fn the_last_statement_decides_the_value() {
    let mut js = sandbox();
    assert_eq!(
        js.eval("var a = 20; var b = 22; a + b;").expect("eval"),
        Value::Number(42.0)
    );
}

#[test]
fn scripts_run_as_ordinary_code_unless_they_ask_for_strict() {
    let mut js = sandbox();
    // Assigning to a name that was never declared makes a global in ordinary
    // code and is an error in strict code.
    assert_eq!(
        js.eval("undeclared = 5; undeclared").expect("eval"),
        Value::Number(5.0)
    );
    let error = js
        .eval("'use strict'; alsoUndeclared = 5;")
        .expect_err("strict code");
    assert!(
        matches!(&error, JsError::Exception { name, .. } if name == "ReferenceError"),
        "{error:?}"
    );
}

#[test]
fn a_last_value_that_cannot_be_copied_fails_eval_but_not_run() {
    let mut js = sandbox();
    let error = js.eval("(function named() {})").expect_err("a function");
    assert!(matches!(error, JsError::Conversion(_)), "{error:?}");
    js.run("(function named() {})").expect("run");
}

#[test]
fn run_keeps_what_the_script_defined() {
    let mut js = sandbox();
    js.run("var kept = 'still here';").expect("run");
    assert_eq!(js.eval("kept").expect("eval"), Value::from("still here"));
}

#[test]
fn run_reports_what_the_script_threw() {
    let mut js = sandbox();
    let error = js
        .run("throw new TypeError('no good')")
        .expect_err("throws");
    assert!(
        matches!(&error, JsError::Exception { name, message, .. }
            if name == "TypeError" && message == "no good"),
        "{error:?}"
    );
}
