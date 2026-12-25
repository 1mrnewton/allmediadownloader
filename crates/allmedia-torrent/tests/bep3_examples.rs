//! Every bencoding example in BEP 3, decoded and encoded.

use allmedia_torrent::bencode::{self, ErrorKind, Item, Value};

#[test]
fn string_example() {
    // "4:spam corresponds to 'spam'"
    assert_eq!(
        bencode::decode(b"4:spam").unwrap().as_bytes(),
        Some(&b"spam"[..])
    );
    assert_eq!(Item::from("spam").encode(), b"4:spam");
}

#[test]
fn integer_examples() {
    // "i3e corresponds to 3 and i-3e corresponds to -3"
    assert_eq!(bencode::decode(b"i3e").unwrap().as_int(), Some(3));
    assert_eq!(bencode::decode(b"i-3e").unwrap().as_int(), Some(-3));
    assert_eq!(Item::from(3).encode(), b"i3e");
    assert_eq!(Item::from(-3).encode(), b"i-3e");
}

#[test]
fn minus_zero_is_invalid() {
    // "i-0e is invalid"
    let error = bencode::decode(b"i-0e").unwrap_err();
    assert_eq!(error.kind(), ErrorKind::NegativeZero);
}

#[test]
fn leading_zeros_are_invalid_but_zero_is_not() {
    // "All encodings with a leading zero, such as i03e, are invalid, other
    // than i0e, which of course corresponds to 0."
    let error = bencode::decode(b"i03e").unwrap_err();
    assert_eq!(error.kind(), ErrorKind::LeadingZero);
    assert_eq!(bencode::decode(b"i0e").unwrap().as_int(), Some(0));
    assert_eq!(Item::from(0).encode(), b"i0e");
}

#[test]
fn list_example() {
    // "l4:spam4:eggse corresponds to ['spam', 'eggs']"
    let value = bencode::decode(b"l4:spam4:eggse").unwrap();
    let items: Vec<&str> = value
        .as_list()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert_eq!(items, ["spam", "eggs"]);
    let item = Item::list([Item::from("spam"), Item::from("eggs")]);
    assert_eq!(item.encode(), b"l4:spam4:eggse");
}

#[test]
fn dictionary_examples() {
    // "d3:cow3:moo4:spam4:eggse corresponds to {'cow': 'moo', 'spam': 'eggs'}"
    let value = bencode::decode(b"d3:cow3:moo4:spam4:eggse").unwrap();
    assert_eq!(value.as_dict().unwrap().len(), 2);
    assert_eq!(value.get("cow").and_then(Value::as_str), Some("moo"));
    assert_eq!(value.get("spam").and_then(Value::as_str), Some("eggs"));
    let item = Item::dict([("spam", Item::from("eggs")), ("cow", Item::from("moo"))]);
    assert_eq!(item.encode(), b"d3:cow3:moo4:spam4:eggse");

    // "d4:spaml1:a1:bee corresponds to {'spam': ['a', 'b']}"
    let value = bencode::decode(b"d4:spaml1:a1:bee").unwrap();
    let list = value.get("spam").and_then(Value::as_list).unwrap();
    let items: Vec<&str> = list.iter().filter_map(Value::as_str).collect();
    assert_eq!(items, ["a", "b"]);
    let item = Item::dict([("spam", Item::list([Item::from("a"), Item::from("b")]))]);
    assert_eq!(item.encode(), b"d4:spaml1:a1:bee");
}

#[test]
fn keys_must_be_strings() {
    // "Keys must be strings and appear in sorted order"
    let error = bencode::decode(b"di1e3:mooe").unwrap_err();
    assert_eq!(error.kind(), ErrorKind::KeyNotString);
}

#[test]
fn keys_sort_as_raw_strings_not_alphanumerics() {
    // Upper case sorts before lower case in raw byte order, and the encoder
    // writes that order whatever order the keys were given in.
    let item = Item::dict([
        ("b", Item::from(1)),
        ("C", Item::from(2)),
        ("a", Item::from(3)),
    ]);
    let bytes = item.encode();
    assert_eq!(bytes, b"d1:Ci2e1:ai3e1:bi1ee");
    assert!(
        bencode::decode(&bytes)
            .unwrap()
            .as_dict()
            .unwrap()
            .is_sorted()
    );
}
