//! How failures inside a script reach the caller.

use allmedia_js::{JsError, Limits, Sandbox, Value};

fn sandbox() -> Sandbox {
    Sandbox::new(Limits::default()).expect("a sandbox")
}

#[test]
fn a_thrown_error_carries_its_message() {
    let mut js = sandbox();
    match js
        .eval("throw new Error('the signature is missing')")
        .expect_err("throws")
    {
        JsError::Exception {
            name,
            message,
            stack,
        } => {
            assert_eq!(name, "Error");
            assert_eq!(message, "the signature is missing");
            assert!(stack.contains("eval_script:1"), "{stack}");
        }
        other => panic!("expected an exception, got {other:?}"),
    }
}

#[test]
fn each_built_in_error_kind_keeps_its_name() {
    let mut js = sandbox();
    for (source, expected) in [
        ("null.property", "TypeError"),
        ("notDefinedAnywhere + 1", "ReferenceError"),
        ("new Array(-1)", "RangeError"),
        ("decodeURIComponent('%')", "URIError"),
        ("throw new EvalError('e')", "EvalError"),
        (
            "(function () { 'use strict'; undeclared = 1; })()",
            "ReferenceError",
        ),
    ] {
        let error = js.eval(source).expect_err(source);
        assert!(
            matches!(&error, JsError::Exception { name, .. } if name == expected),
            "{source}: {error:?}"
        );
    }
}

#[test]
fn an_error_class_of_the_scripts_own_keeps_its_name_and_message() {
    let mut js = sandbox();
    let error = js
        .eval(
            "class CipherError extends Error {
                 constructor(message) { super(message); this.name = 'CipherError'; }
             }
             throw new CipherError('step 3 failed');",
        )
        .expect_err("throws");
    assert!(
        matches!(&error, JsError::Exception { name, message, .. }
            if name == "CipherError" && message == "step 3 failed"),
        "{error:?}"
    );
}

#[test]
fn the_stack_lists_functions_innermost_first() {
    let mut js = sandbox();
    let error = js
        .eval(
            "function innermost() { throw new Error('deep'); }
             function middle() { innermost(); }
             function outermost() { middle(); }
             outermost();",
        )
        .expect_err("throws");
    let JsError::Exception { stack, .. } = error else {
        panic!("expected an exception")
    };
    let lines: Vec<&str> = stack.lines().map(str::trim).collect();
    assert!(lines[0].starts_with("at innermost"), "{stack}");
    assert!(lines[1].starts_with("at middle"), "{stack}");
    assert!(lines[2].starts_with("at outermost"), "{stack}");
}

#[test]
fn a_message_in_any_script_arrives_intact() {
    let mut js = sandbox();
    let error = js
        .eval("throw new Error('\u{5931}\u{6557} \u{1f6ab} \u{00e9}chec')")
        .expect_err("throws");
    assert!(
        matches!(&error, JsError::Exception { message, .. }
            if message == "\u{5931}\u{6557} \u{1f6ab} \u{00e9}chec"),
        "{error:?}"
    );
}

#[test]
fn a_thrown_value_that_is_not_an_error_is_described() {
    let mut js = sandbox();
    for (source, expected) in [
        ("throw 'just text'", "just text"),
        ("throw 42", "42"),
        ("throw 1.5", "1.5"),
        ("throw true", "true"),
        ("throw undefined", "undefined"),
        (
            "throw { message: 'object with a message' }",
            "object with a message",
        ),
    ] {
        match js.eval(source).expect_err(source) {
            JsError::Exception {
                name,
                message,
                stack,
            } => {
                assert_eq!(name, "", "{source}");
                assert_eq!(message, expected, "{source}");
                assert_eq!(stack, "", "{source}");
            }
            other => panic!("{source}: expected an exception, got {other:?}"),
        }
    }
    let error = js.eval("throw { code: 7 }").expect_err("throws");
    assert!(
        matches!(&error, JsError::Exception { message, .. } if message.contains("was thrown")),
        "{error:?}"
    );
}

#[test]
fn describing_a_thrown_value_calls_neither_its_tostring_nor_its_valueof() {
    let mut js = sandbox();
    // The thrown object would count every attempt to turn it into text.
    let error = js
        .eval(
            "var asked = 0;
             throw {
                 toString: function () { asked++; return 'from toString'; },
                 valueOf: function () { asked++; return 1; }
             };",
        )
        .expect_err("throws");
    assert!(matches!(error, JsError::Exception { .. }), "{error:?}");
    assert_eq!(js.eval("asked").expect("eval"), Value::from(0));
}

#[test]
fn an_error_whose_message_cannot_be_read_still_arrives() {
    let mut js = sandbox();
    let error = js
        .eval(
            "var error = new Error('hidden');
             Object.defineProperty(error, 'message', { get: function () { throw new Error('no'); } });
             throw error;",
        )
        .expect_err("throws");
    assert!(
        matches!(&error, JsError::Exception { name, message, .. } if name == "Error" && message.is_empty()),
        "{error:?}"
    );
    // Nothing was left behind by the failed read.
    assert_eq!(js.eval("1 + 1").expect("eval"), Value::from(2));
}

#[test]
fn error_text_of_any_length_is_cut_to_a_few_kilobytes() {
    let mut js = sandbox();
    let error = js
        .eval(
            "var error = new Error('m'.repeat(5000000));
             error.name = 'N'.repeat(5000000);
             error.stack = 's'.repeat(5000000);
             throw error;",
        )
        .expect_err("throws");
    let JsError::Exception {
        name,
        message,
        stack,
    } = error
    else {
        panic!("expected an exception")
    };
    assert_eq!(name.len(), 256);
    assert_eq!(message.len(), 8 * 1024);
    assert_eq!(stack.len(), 8 * 1024);
    assert!(message.starts_with("mmmm") && message.ends_with("m..."));

    let error = js.eval("throw 't'.repeat(5000000)").expect_err("throws");
    assert!(
        matches!(&error, JsError::Exception { message, .. } if message.len() == 8 * 1024),
        "a thrown string is cut too"
    );
}

#[test]
fn a_syntax_error_is_reported_as_one() {
    let mut js = sandbox();
    for source in [
        "var = 5;",
        "function ( {",
        "1 +",
        "if (true) {",
        "let x = 1; let x = 2;",
        "'unterminated",
        "return 5;",
        "a b c",
    ] {
        let error = js.eval(source).expect_err(source);
        assert!(
            matches!(error, JsError::Syntax { .. }),
            "{source}: {error:?}"
        );
        let error = js.run(source).expect_err(source);
        assert!(
            matches!(error, JsError::Syntax { .. }),
            "{source}: {error:?}"
        );
    }
}

#[test]
fn a_syntax_error_says_where() {
    let mut js = sandbox();
    let error = js
        .eval("var fine = 1;\nvar alsoFine = 2;\n   function ( {")
        .expect_err("syntax");
    let JsError::Syntax { message, stack } = &error else {
        panic!("expected a syntax error")
    };
    assert!(!message.is_empty());
    assert!(stack.contains("eval_script:3:"), "{stack}");
    assert!(error.to_string().starts_with("syntax error: "), "{error}");
    assert!(error.to_string().contains("eval_script:3:"), "{error}");
}

#[test]
fn a_script_with_a_syntax_error_runs_no_part_of_itself() {
    let mut js = sandbox();
    js.eval("var ranAnyway = true;\nthis is not javascript")
        .expect_err("syntax");
    assert_eq!(
        js.eval("typeof ranAnyway").expect("eval"),
        Value::from("undefined")
    );
}

#[test]
fn text_the_script_fails_to_parse_while_loading_is_reported_as_a_syntax_error_with_its_stack() {
    let mut js = sandbox();
    let error = js.eval("JSON.parse('{ not json')").expect_err("syntax");
    let JsError::Syntax { stack, .. } = &error else {
        panic!("expected a syntax error: {error:?}")
    };
    // The stack shows it came from a call the script made, not from the
    // source text itself.
    assert!(stack.contains("at parse"), "{stack}");
}

#[test]
fn an_empty_script_is_fine() {
    let mut js = sandbox();
    assert_eq!(js.eval("").expect("eval"), Value::Undefined);
    assert_eq!(
        js.eval("  \n // only a comment\n").expect("eval"),
        Value::Undefined
    );
    js.run("").expect("run");
}

#[test]
fn errors_print_as_one_readable_line() {
    let mut js = sandbox();
    let error = js
        .eval("throw new TypeError('wrong kind')")
        .expect_err("throws");
    assert_eq!(error.to_string(), "the script threw TypeError: wrong kind");
    let error = js.call("nowhere", &[]).expect_err("missing");
    assert_eq!(
        error.to_string(),
        "`nowhere` is not a function in the sandbox"
    );
    let boxed: Box<dyn std::error::Error + Send + Sync> = Box::new(error);
    assert!(!boxed.to_string().is_empty());
}
