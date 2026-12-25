//! Values crossing the boundary in both directions.

use allmedia_js::{JsError, Limits, Sandbox, Value};

/// A sandbox with a function that hands its argument straight back.
fn sandbox() -> Sandbox {
    let mut js = Sandbox::new(Limits::default()).expect("a sandbox");
    js.run("function same(value) { return value; }")
        .expect("run");
    js
}

fn round_trip(js: &mut Sandbox, value: &Value) -> Value {
    js.call("same", std::slice::from_ref(value))
        .expect("round trip")
}

fn object(properties: &[(&str, Value)]) -> Value {
    Value::Object(
        properties
            .iter()
            .map(|(key, value)| ((*key).to_owned(), value.clone()))
            .collect(),
    )
}

#[test]
fn plain_values_round_trip() {
    let mut js = sandbox();
    for value in [
        Value::Undefined,
        Value::Null,
        Value::Bool(true),
        Value::Bool(false),
        Value::Number(0.0),
        Value::Number(-1.5),
        Value::from("text"),
        Value::from(""),
        Value::Array(vec![]),
        Value::Object(vec![]),
    ] {
        assert_eq!(round_trip(&mut js, &value), value);
    }
}

#[test]
fn nested_arrays_and_objects_round_trip() {
    let mut js = sandbox();
    let value = object(&[
        ("title", Value::from("clip")),
        (
            "sizes",
            Value::Array(vec![Value::from(360), Value::from(720), Value::from(1080)]),
        ),
        (
            "formats",
            Value::Array(vec![
                object(&[("id", Value::from("a")), ("tags", Value::Array(vec![]))]),
                object(&[("id", Value::from("b")), ("extra", Value::Null)]),
            ]),
        ),
        (
            "deep",
            Value::Array(vec![Value::Array(vec![Value::Array(vec![Value::Bool(
                true,
            )])])]),
        ),
        ("missing", Value::Undefined),
    ]);
    assert_eq!(round_trip(&mut js, &value), value);
}

#[test]
fn unicode_strings_round_trip() {
    let mut js = sandbox();
    for text in [
        "Akwaaba",
        "\u{00e9}t\u{00e9} na\u{00ef}ve",
        "\u{65e5}\u{672c}\u{8a9e}",
        "\u{1f3ac} \u{1f600}",
        "\u{0646}\u{0635} \u{05e2}\u{05d1}\u{05e8}\u{05d9}\u{05ea}",
        "line\nbreak\ttab \"quoted\" back\\slash",
        "zero\0inside",
        "\u{feff}mark",
    ] {
        assert_eq!(
            round_trip(&mut js, &Value::from(text)),
            Value::from(text),
            "{text:?}"
        );
    }
}

#[test]
fn a_script_sees_string_lengths_in_utf16_units() {
    let mut js = sandbox();
    js.run("function size(text) { return text.length; }")
        .expect("run");
    // One code point outside the basic plane is two units to a script.
    assert_eq!(
        js.call("size", &[Value::from("\u{1f3ac}")]).expect("call"),
        Value::from(2)
    );
    assert_eq!(
        js.call("size", &[Value::from("\u{00e9}")]).expect("call"),
        Value::from(1)
    );
}

#[test]
fn unicode_property_names_round_trip() {
    let mut js = sandbox();
    let value = object(&[
        ("\u{540d}\u{524d}", Value::from(1)),
        ("\u{1f511}", Value::from(2)),
    ]);
    assert_eq!(round_trip(&mut js, &value), value);
}

#[test]
fn nan_and_the_infinities_cross_unchanged() {
    let mut js = sandbox();
    let back = round_trip(&mut js, &Value::Number(f64::NAN));
    assert!(back.as_f64().expect("a number").is_nan());
    assert!(
        js.eval("0 / 0")
            .expect("eval")
            .as_f64()
            .expect("a number")
            .is_nan()
    );
    js.run("function isNanInside(value) { return value !== value; }")
        .expect("run");
    assert_eq!(
        js.call("isNanInside", &[Value::Number(f64::NAN)])
            .expect("call"),
        Value::Bool(true)
    );

    assert_eq!(
        round_trip(&mut js, &Value::Number(f64::INFINITY)),
        Value::Number(f64::INFINITY)
    );
    assert_eq!(
        round_trip(&mut js, &Value::Number(f64::NEG_INFINITY)),
        Value::Number(f64::NEG_INFINITY)
    );
    assert_eq!(
        js.eval("-1 / 0").expect("eval"),
        Value::Number(f64::NEG_INFINITY)
    );
}

#[test]
fn negative_zero_keeps_its_sign() {
    let mut js = sandbox();
    let back = round_trip(&mut js, &Value::Number(-0.0))
        .as_f64()
        .expect("a number");
    assert!(back == 0.0 && back.is_sign_negative());
    let made = js.eval("-0").expect("eval").as_f64().expect("a number");
    assert!(made == 0.0 && made.is_sign_negative());
}

#[test]
fn large_numbers_are_f64_and_lose_precision_as_they_do_in_a_script() {
    let mut js = sandbox();
    // Whole numbers are exact up to 2^53.
    let exact = 9_007_199_254_740_992.0_f64;
    assert_eq!(
        round_trip(&mut js, &Value::Number(exact)),
        Value::Number(exact)
    );
    assert_eq!(js.eval("2 ** 53").expect("eval"), Value::Number(exact));
    // One more does not exist as an f64, in Rust or in a script.
    assert_eq!(js.eval("2 ** 53 + 1").expect("eval"), Value::Number(exact));
    assert_eq!(
        js.eval("9007199254740993").expect("eval"),
        Value::Number(exact)
    );

    for number in [
        f64::MAX,
        f64::MIN,
        f64::MIN_POSITIVE,
        5e-324,
        1e300,
        -1e300,
        4_294_967_296.0,
    ] {
        assert_eq!(
            round_trip(&mut js, &Value::Number(number)),
            Value::Number(number)
        );
    }
    assert_eq!(
        js.eval("Number.MAX_VALUE").expect("eval"),
        Value::Number(f64::MAX)
    );
    assert_eq!(
        js.eval("1e308 * 10").expect("eval"),
        Value::Number(f64::INFINITY)
    );
    // Numbers that fit an integer inside the engine still come back as f64.
    assert_eq!(
        js.eval("2147483647 + 1").expect("eval"),
        Value::Number(2_147_483_648.0)
    );
}

#[test]
fn holes_in_an_array_arrive_as_undefined() {
    let mut js = sandbox();
    assert_eq!(
        js.eval("[1, , 3]").expect("eval"),
        Value::Array(vec![Value::from(1), Value::Undefined, Value::from(3)])
    );
}

#[test]
fn object_properties_keep_the_engines_order() {
    let mut js = sandbox();
    // Whole-number keys come first in rising order, then the rest in the
    // order they were added: the language's own rule.
    let value = js
        .eval("({ b: 1, 2: 'two', a: 2, 1: 'one' })")
        .expect("eval");
    let keys: Vec<&str> = value
        .as_object()
        .expect("an object")
        .iter()
        .map(|(key, _)| key.as_str())
        .collect();
    assert_eq!(keys, ["1", "2", "b", "a"]);
}

#[test]
fn only_own_enumerable_string_keys_are_copied() {
    let mut js = sandbox();
    let value = js
        .eval(
            "var base = { inherited: 1 };
             var made = Object.create(base);
             made.own = 2;
             made[Symbol('hidden')] = 3;
             Object.defineProperty(made, 'quiet', { value: 4, enumerable: false });
             made",
        )
        .expect("eval");
    assert_eq!(value, object(&[("own", Value::from(2))]));
}

#[test]
fn a_getter_is_read_like_any_property() {
    let mut js = sandbox();
    let value = js
        .eval("({ get computed() { return 6 * 7; } })")
        .expect("eval");
    assert_eq!(value, object(&[("computed", Value::from(42))]));
}

#[test]
fn a_getter_that_throws_fails_the_copy_with_its_exception() {
    let mut js = sandbox();
    let error = js
        .eval("({ get broken() { throw new Error('no value'); } })")
        .expect_err("throws");
    assert!(
        matches!(&error, JsError::Exception { message, .. } if message == "no value"),
        "{error:?}"
    );
    assert!(!js.is_poisoned());
}

#[test]
fn objects_of_built_in_classes_are_copied_as_their_own_properties() {
    let mut js = sandbox();
    // A date, a map and a regular expression keep their content in internal
    // slots, not in properties, so nothing of it crosses. A script should
    // turn them into strings or arrays itself.
    assert_eq!(js.eval("new Date(0)").expect("eval"), Value::Object(vec![]));
    assert_eq!(
        js.eval("new Map([[1, 2]])").expect("eval"),
        Value::Object(vec![])
    );
    assert_eq!(js.eval("/a+/g").expect("eval"), Value::Object(vec![]));
    assert_eq!(
        js.eval("new Error('as a value')").expect("eval"),
        Value::Object(vec![])
    );
    assert_eq!(
        js.eval("new Date(0).toISOString()").expect("eval"),
        Value::from("1970-01-01T00:00:00.000Z")
    );
    assert_eq!(
        js.eval("Array.from(new Map([[1, 2]]))").expect("eval"),
        Value::Array(vec![Value::Array(vec![Value::from(1), Value::from(2)])])
    );
}

#[test]
fn a_class_instance_is_copied_as_its_fields() {
    let mut js = sandbox();
    let value = js
        .eval("class Point { constructor() { this.x = 1; this.y = 2; } norm() {} } new Point()")
        .expect("eval");
    assert_eq!(
        value,
        object(&[("x", Value::from(1)), ("y", Value::from(2))])
    );
}

#[test]
fn typed_arrays_are_copied_as_objects_with_index_keys() {
    let mut js = sandbox();
    let value = js.eval("new Uint8Array([7, 8])").expect("eval");
    assert_eq!(
        value,
        object(&[("0", Value::from(7)), ("1", Value::from(8))])
    );
    assert_eq!(
        js.eval("Array.from(new Uint8Array([7, 8]))").expect("eval"),
        Value::Array(vec![Value::from(7), Value::from(8)])
    );
}

#[test]
fn what_has_no_place_in_a_value_is_refused() {
    let mut js = sandbox();
    for source in [
        "(function () {})",
        "(() => 1)",
        "class A {}; A",
        "Math.max",
        "Symbol('s')",
        "10n",
        "Promise.resolve(1)",
        "new Proxy({}, {})",
        "new Proxy([], {})",
        "[1, function () {}]",
        "({ nested: { deeper: Symbol.iterator } })",
    ] {
        let error = js.eval(source).expect_err(source);
        assert!(
            matches!(error, JsError::Conversion(_)),
            "{source}: {error:?}"
        );
    }
    assert!(!js.is_poisoned());
}

#[test]
fn a_string_with_half_a_surrogate_pair_is_refused() {
    let mut js = sandbox();
    for source in [
        "'\\ud83c'",
        "'ok \\udfac'",
        "'\\ud83c\\udfac'.slice(0, 1)",
        "({ '\\ud800': 1 })",
    ] {
        let error = js.eval(source).expect_err(source);
        assert!(
            matches!(&error, JsError::Conversion(reason) if reason.contains("surrogate")),
            "{source}: {error:?}"
        );
    }
    // The whole pair is fine.
    assert_eq!(
        js.eval("'\\ud83c\\udfac'").expect("eval"),
        Value::from("\u{1f3ac}")
    );
}

#[test]
fn a_value_that_contains_itself_is_refused() {
    let mut js = sandbox();
    let error = js
        .eval("var loop = {}; loop.self = loop; loop")
        .expect_err("a cycle");
    assert!(matches!(error, JsError::Conversion(_)), "{error:?}");
    let error = js
        .eval("var ring = []; ring.push(ring); ring")
        .expect_err("a cycle");
    assert!(matches!(error, JsError::Conversion(_)), "{error:?}");
    assert!(!js.is_poisoned());
}

#[test]
fn nesting_is_allowed_up_to_128_levels() {
    let mut js = sandbox();
    js.run("function nest(levels) { var v = 0; for (var i = 0; i < levels; i++) { v = [v]; } return v; }")
        .expect("run");
    let mut expected = Value::from(0);
    for _ in 0..128 {
        expected = Value::Array(vec![expected]);
    }
    assert_eq!(
        js.call("nest", &[Value::from(128)]).expect("128 levels"),
        expected
    );
    let error = js
        .call("nest", &[Value::from(129)])
        .expect_err("129 levels");
    assert!(matches!(error, JsError::Conversion(_)), "{error:?}");

    // The same bound holds on the way in.
    assert_eq!(round_trip(&mut js, &expected), expected);
    let too_deep = Value::Array(vec![expected]);
    let error = js.call("same", &[too_deep]).expect_err("129 levels in");
    assert!(matches!(error, JsError::Conversion(_)), "{error:?}");
}

#[test]
fn a_key_named_proto_is_an_ordinary_property() {
    let mut js = sandbox();
    js.run("function inspect(o) { return [Object.keys(o), Object.getPrototypeOf(o) === Object.prototype]; }")
        .expect("run");
    let value = object(&[("__proto__", object(&[("polluted", Value::Bool(true))]))]);
    assert_eq!(
        js.call("inspect", std::slice::from_ref(&value))
            .expect("call"),
        Value::Array(vec![
            Value::Array(vec![Value::from("__proto__")]),
            Value::Bool(true)
        ])
    );
    assert_eq!(round_trip(&mut js, &value), value);
    assert_eq!(js.eval("({}).polluted").expect("eval"), Value::Undefined);
}

#[test]
fn a_key_given_twice_keeps_its_last_value() {
    let mut js = sandbox();
    let value = object(&[("k", Value::from(1)), ("k", Value::from(2))]);
    assert_eq!(
        round_trip(&mut js, &value),
        object(&[("k", Value::from(2))])
    );
}

#[test]
fn a_large_string_round_trips() {
    let mut js = sandbox();
    let text = "0123456789abcdef".repeat(64 * 1024);
    assert_eq!(
        round_trip(&mut js, &Value::from(text.as_str())),
        Value::from(text)
    );
}

#[test]
fn a_large_array_round_trips() {
    let mut js = sandbox();
    let items: Vec<Value> = (0..50_000).map(Value::from).collect();
    let value = Value::Array(items);
    assert_eq!(round_trip(&mut js, &value), value);
}

#[test]
fn a_value_outlives_its_sandbox() {
    let value = {
        let mut js = sandbox();
        js.eval("({ kept: ['after', 'the', 'sandbox'] })")
            .expect("eval")
    };
    let moved = std::thread::spawn(move || value).join().expect("join");
    assert_eq!(
        moved
            .get("kept")
            .and_then(Value::as_array)
            .map(<[Value]>::len),
        Some(3)
    );
}
